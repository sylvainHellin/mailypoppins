//! The windowed listing: a run of one mailbox's rows around a place, read
//! without reading the rest of the mailbox (`message.list_window`).
//!
//! ## The order and its keys
//!
//! A window is a slice of [`super::read::list_mailbox`]'s order,
//! `date_sort DESC, id DESC`, which is the `messages_list` index's own order.
//! Each row's place in it is its [`ListKey`], `(date_sort, id)`, with the
//! `NULL` of a row written without a `date_sort` read as [`UNDATED`]: SQLite
//! sorts `NULL` below every integer, and `-2^53` is below every stamp ingest
//! writes (a parsed date's unix time is above `-2^43`), so it keeps the key's
//! order the listing's while staying an integer a JavaScript client holds
//! exactly. Ingest stamps every row it writes (`0` for a `Date:` it cannot
//! parse), so an undated row is a legacy one, but a window must still list it
//! where the listing does. A gap below [`BOTTOM`], which only a hand-made
//! cursor or `ord` names, is the bottom.
//!
//! ## Gaps
//!
//! Every place a window is asked around resolves to a gap between two rows,
//! written as a key `g`: the rows above the gap are those with a key greater
//! than `g`, the rows below it those with a key at or below `g`. The top of
//! the mailbox is `(i64::MAX, i64::MAX)`, the bottom `(UNDATED, UNDATED)`, and
//! the gap just above a row is that row's key. Keys are integer pairs, so the
//! gap just below a row `(d, i)` is `(d, i - 1)` whether or not a row holds
//! that key. A cursor is a gap, so it names a place between rows that stays
//! put when rows are inserted or removed around it.
//!
//! ## Statements
//!
//! Every statement walks `messages_list` from a seek on
//! `(account, mailbox, date_sort, id)`. Undated rows are read by statements of
//! their own, because a row-value comparison with a `NULL` member is never
//! true; they sit at the end of the index, so a walk that runs out of dated
//! rows continues into them and a walk that starts among them continues into
//! the dated ones. All statements of one window read one snapshot.

use anyhow::{Context, Result};
use mp_protocol::listing::ORD_UNDATED;
use rusqlite::{OptionalExtension, ToSql};

use super::read::{listing_select, listing_select_with, row_from_sql, DatedRow, MAILBOX_TOTAL_SQL};
use super::Store;

/// The key of a row stored without a `date_sort`, which sorts below every
/// dated row: the protocol's [`ORD_UNDATED`].
pub const UNDATED: i64 = ORD_UNDATED;

/// A row's place in the listing order: `(date_sort, id)`, compared as a pair,
/// greater meaning nearer the top.
pub type ListKey = (i64, i64);

/// The gap above every row.
pub const TOP: ListKey = (i64::MAX, i64::MAX);

/// The gap below every row.
pub const BOTTOM: ListKey = (UNDATED, UNDATED);

/// The key of a row from its `date_sort` column and its id.
pub fn key_of(date_sort: Option<i64>, id: i64) -> ListKey {
    (date_sort.unwrap_or(UNDATED), id)
}

/// The key of a listed row.
pub fn key_of_row(row: &DatedRow) -> ListKey {
    key_of(row.1, row.0.id)
}

/// Where a window is read around.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// The top of the mailbox.
    Start,
    /// The bottom of the mailbox.
    End,
    /// A gap, as a cursor names it.
    Gap(ListKey),
    /// The gap just above the row `id` of this mailbox; when the mailbox no
    /// longer holds it, `fallback` (the key it had), else the top.
    Row { id: i64, fallback: Option<ListKey> },
    /// The gap above the row at this index of the order, the bottom past the
    /// last row.
    Position(u64),
    /// The gap above the newest row dated at or before this unix time.
    Date(i64),
}

/// One window of a mailbox, read in one snapshot.
#[derive(Debug)]
pub struct Window {
    /// The rows, in listing order.
    pub rows: Vec<DatedRow>,
    /// How many of `rows` are above the anchor's gap.
    pub anchor_index: usize,
    /// How many rows the mailbox holds.
    pub total: usize,
    /// The index of `rows[0]` in the whole order (of the gap, for no rows).
    pub position: usize,
    /// The gap the anchor resolved to.
    pub gap: ListKey,
}

impl Window {
    /// The gap just above the first row, or the anchor's gap for no rows.
    pub fn before_gap(&self) -> ListKey {
        self.rows.first().map_or(self.gap, key_of_row)
    }

    /// The gap just below the last row, or the anchor's gap for no rows.
    pub fn after_gap(&self) -> ListKey {
        self.rows.last().map_or(self.gap, |row| {
            let (date, id) = key_of_row(row);
            (date, id.saturating_sub(1))
        })
    }

    /// Whether the first row is the mailbox's first.
    pub fn at_start(&self) -> bool {
        self.position == 0
    }

    /// Whether the last row is the mailbox's last.
    pub fn at_end(&self) -> bool {
        self.position + self.rows.len() >= self.total
    }
}

/// Read `before` rows above `anchor`'s gap and `after` rows below it, with the
/// mailbox's total and the window's position, in one snapshot.
///
/// `before` and `after` are taken as given: the caller clamps them.
pub fn list_window(
    store: &Store,
    account: &str,
    mailbox: &str,
    anchor: Anchor,
    before: usize,
    after: usize,
) -> Result<Window> {
    let snapshot = store.cached_transaction()?;
    let total: i64 = store.cached_row(MAILBOX_TOTAL_SQL, (account, mailbox), |row| row.get(0))?;
    let total = usize::try_from(total).unwrap_or(0);
    let read = Read {
        store,
        account,
        mailbox,
    };

    // The gap, and how many rows lie above it when the anchor already says so
    // without a count: an edge, or a position inside the mailbox.
    let (gap, known_above) = match anchor {
        Anchor::Start => (TOP, Some(0)),
        Anchor::End => (BOTTOM, Some(total)),
        Anchor::Gap(gap) => (gap, None),
        Anchor::Row { id, fallback } => match read.key_of_id(id)? {
            Some(key) => (key, None),
            None => (fallback.unwrap_or(TOP), None),
        },
        Anchor::Position(p) => match usize::try_from(p).ok().filter(|p| *p < total) {
            Some(0) => (TOP, Some(0)),
            Some(p) => (read.key_at(p)?.unwrap_or(BOTTOM), Some(p)),
            None => (BOTTOM, Some(total)),
        },
        Anchor::Date(stamp) => ((stamp, i64::MAX), None),
    };
    let gap = gap.max(BOTTOM);

    let mut rows = read.above(gap, before)?;
    rows.reverse();
    let anchor_index = rows.len();
    rows.extend(read.at_or_below(gap, after)?);

    let above = match known_above {
        Some(above) => above,
        None if gap == TOP => 0,
        None if gap == BOTTOM => total,
        // Counted above the first row rather than above the gap: the walk
        // skips the rows `before` has just read.
        None => match rows.first() {
            Some(first) => read.count_above(key_of_row(first))? + anchor_index,
            None => read.count_above(gap)?,
        },
    };
    drop(snapshot);
    Ok(Window {
        anchor_index,
        total,
        position: above.saturating_sub(anchor_index),
        gap,
        rows,
    })
}

/// The fields of one row a list filter tests, borrowed from the walk, each
/// `NULL` read as empty as the wire row spells it.
#[derive(Clone, Copy, Debug)]
pub struct FilterRow<'a> {
    pub id: i64,
    pub message_id: &'a str,
    pub subject: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    /// The `Date:` header as stored.
    pub date_display: &'a str,
    /// The IMAP flag string as stored.
    pub flags: &'a str,
}

impl FilterRow<'_> {
    /// The flags, parsed as [`super::read::MessageRow::flags`] parses them.
    pub fn flags(&self) -> crate::types::MessageFlags {
        crate::types::MessageFlags::parse(self.flags)
    }
}

/// A window of the rows a filter keeps.
#[derive(Debug)]
pub struct Filtered {
    /// The window, every place in it (`position`, `anchor_index`, `total`
    /// and so the edges) counted in the filtered order.
    pub window: Window,
    /// How many rows the mailbox holds, kept or not.
    pub mailbox_total: usize,
}

/// [`list_window`] over the rows of `account`/`mailbox` that `keep` keeps, in
/// one snapshot.
///
/// The filter is a predicate in Rust, so the read walks the whole mailbox on
/// `messages_list` once, handing `keep` each row's fields, and then reads the
/// window's own rows (at most `before + after`) by id. Anchors resolve to a
/// gap as [`list_window`]'s do, a row the filter drops anchoring at its
/// place, except a position, which counts kept rows.
pub fn filtered_window(
    store: &Store,
    account: &str,
    mailbox: &str,
    anchor: Anchor,
    before: usize,
    after: usize,
    keep: &mut dyn FnMut(&FilterRow<'_>) -> bool,
) -> Result<Filtered> {
    let snapshot = store.cached_transaction()?;
    let mut kept = Vec::new();
    let mailbox_total = walk(store, account, mailbox, &mut |key, row| {
        if keep(row) {
            kept.push(key);
        }
    })?;
    let read = Read {
        store,
        account,
        mailbox,
    };
    let gap = match anchor {
        Anchor::Start => TOP,
        Anchor::End => BOTTOM,
        Anchor::Gap(gap) => gap,
        Anchor::Row { id, fallback } => match read.key_of_id(id)? {
            Some(key) => key,
            None => fallback.unwrap_or(TOP),
        },
        Anchor::Position(p) => usize::try_from(p)
            .ok()
            .and_then(|p| kept.get(p).copied())
            .unwrap_or(BOTTOM),
        Anchor::Date(stamp) => (stamp, i64::MAX),
    };
    let gap = gap.max(BOTTOM);
    // `kept` runs down the order, so the keys above the gap lead it.
    let above = kept.partition_point(|key| *key > gap);
    let first = above.saturating_sub(before);
    let end = above.saturating_add(after).min(kept.len());
    let mut stmt = store.conn().prepare_cached(&row_of_id_sql())?;
    let rows = kept[first..end]
        .iter()
        .map(|&(_, id)| {
            stmt.query_row([id], |row| Ok((row_from_sql(row)?, row.get(16)?)))
                .with_context(|| format!("reading the filtered row {id}"))
        })
        .collect::<Result<Vec<DatedRow>>>()?;
    drop(stmt);
    drop(snapshot);
    Ok(Filtered {
        window: Window {
            rows,
            anchor_index: above - first,
            total: kept.len(),
            position: first,
            gap,
        },
        mailbox_total,
    })
}

/// The ids of the rows of `account`/`mailbox` that `keep` keeps, in listing
/// order, with how many rows the mailbox holds, in one snapshot: one walk on
/// `messages_list`.
pub fn filtered_ids(
    store: &Store,
    account: &str,
    mailbox: &str,
    keep: &mut dyn FnMut(&FilterRow<'_>) -> bool,
) -> Result<(Vec<i64>, usize)> {
    let snapshot = store.cached_transaction()?;
    let mut ids = Vec::new();
    let total = walk(store, account, mailbox, &mut |(_, id), row| {
        if keep(row) {
            ids.push(id);
        }
    })?;
    drop(snapshot);
    Ok((ids, total))
}

/// Hand `visit` every row of `account`/`mailbox` in listing order, with its
/// key, and answer how many there were. The caller holds the snapshot.
fn walk(
    store: &Store,
    account: &str,
    mailbox: &str,
    visit: &mut dyn FnMut(ListKey, &FilterRow<'_>),
) -> Result<usize> {
    fn text<'r>(row: &'r rusqlite::Row<'_>, index: usize) -> rusqlite::Result<&'r str> {
        Ok(row.get_ref(index)?.as_str_or_null()?.unwrap_or_default())
    }
    let mut stmt = store.conn().prepare_cached(WALK_SQL)?;
    let mut rows = stmt.query((account, mailbox))?;
    let mut count = 0;
    while let Some(row) = rows.next().context("walking a mailbox for a filter")? {
        let id: i64 = row.get(0)?;
        let key = key_of(row.get(1)?, id);
        let filter_row = FilterRow {
            id,
            message_id: text(row, 2)?,
            subject: text(row, 3)?,
            from: text(row, 4)?,
            to: text(row, 5)?,
            date_display: text(row, 6)?,
            flags: text(row, 7)?,
        };
        visit(key, &filter_row);
        count += 1;
    }
    Ok(count)
}

/// Every row of mailbox `?2` of account `?1`, in listing order, with the
/// fields a filter tests.
const WALK_SQL: &str =
    "SELECT id, date_sort, message_id, subject, from_, to_, date_display, flags \
     FROM messages WHERE account = ?1 AND mailbox = ?2 \
     ORDER BY date_sort DESC, id DESC";

/// The listed row `?1`, as a window reads it.
fn row_of_id_sql() -> String {
    format!("{} WHERE messages.id = ?1", listing_select())
}

/// The listed row `id`, as a window reads it, with whether its mailbox holds
/// another row under the same `Message-ID` (PERSO-244), or `None` when the
/// store holds no row `id`.
///
/// What a `list.patch` reads for each row a user action changed: one
/// statement on the row's primary key, its twin probe on
/// `messages_message_id` folded in, so a patch adds one indexed read per row.
/// `message_id` is the row's `Message-ID` as the caller already holds it,
/// which the probe needs before the row is read.
pub fn dated_row_by_id(
    store: &Store,
    id: i64,
    message_id: &str,
) -> Result<Option<(DatedRow, bool)>> {
    store
        .cached_row(
            &row_by_id_sql(),
            (id, crate::selector::message_key(message_id)),
            |row| Ok(((row_from_sql(row)?, row.get(16)?), row.get(17)?)),
        )
        .optional()
        .with_context(|| format!("reading the listed row {id}"))
}

/// The key row `id` has, from its `date_sort`, or `None` when the store holds
/// no row `id`: one read on the primary key, for the `remove` a user action's
/// `list.patch` names after the commit took the row away.
pub fn key_by_id(store: &Store, id: i64) -> Result<Option<ListKey>> {
    store
        .cached_row(
            "SELECT date_sort FROM messages WHERE id = ?1",
            [id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()
        .map(|date| date.map(|date| key_of(date, id)))
        .with_context(|| format!("reading the place of row {id}"))
}

/// The ids of the rows `account`/`mailbox` holds under `message_id`, with or
/// without its angle brackets, on `messages_message_id` as [`dated_row_by_id`]
/// probes it: the copies whose listed `key` a copy arriving or leaving
/// changes (PERSO-244).
pub fn copy_ids(store: &Store, account: &str, mailbox: &str, message_id: &str) -> Result<Vec<i64>> {
    let mut stmt = store.conn().prepare_cached(
        "SELECT id FROM messages INDEXED BY messages_message_id \
         WHERE message_id IN (?1, '<' || ?1 || '>') AND account = ?2 AND mailbox = ?3",
    )?;
    let ids = stmt
        .query_map(
            (crate::selector::message_key(message_id), account, mailbox),
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<Vec<i64>>>()
        .with_context(|| format!("reading the copies of {message_id} in {account}/{mailbox}"))?;
    Ok(ids)
}

/// The statement of [`dated_row_by_id`]: `?1` the row id, `?2` the
/// `Message-ID` without angle brackets. The probe is pinned to
/// `messages_message_id` for the reason `TWINS_SQL` is.
fn row_by_id_sql() -> String {
    format!(
        "{} WHERE messages.id = ?1",
        listing_select_with(
            ", (SELECT COUNT(*) > 1 FROM messages AS twin INDEXED BY messages_message_id \
             WHERE twin.message_id IN (?2, '<' || ?2 || '>') \
             AND twin.account = messages.account AND twin.mailbox = messages.mailbox)"
        )
    )
}

/// The statements of one window, over one account's mailbox.
struct Read<'a> {
    store: &'a Store,
    account: &'a str,
    mailbox: &'a str,
}

impl Read<'_> {
    /// The key of row `id` when this mailbox holds it.
    fn key_of_id(&self, id: i64) -> Result<Option<ListKey>> {
        self.store
            .cached_row(KEY_OF_ID_SQL, (self.account, self.mailbox, id), |row| {
                Ok(key_of(row.get(0)?, id))
            })
            .optional()
            .context("reading the key of an anchor row")
    }

    /// The key of the row at index `offset` of the order.
    fn key_at(&self, offset: usize) -> Result<Option<ListKey>> {
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        self.store
            .cached_row(KEY_AT_SQL, (self.account, self.mailbox, offset), |row| {
                Ok(key_of(row.get(0)?, row.get(1)?))
            })
            .optional()
            .context("reading the key at a position")
    }

    /// Up to `limit` rows below `gap`, nearest first.
    fn at_or_below(&self, gap: ListKey, limit: usize) -> Result<Vec<DatedRow>> {
        let mut out = Vec::new();
        if gap.0 != UNDATED {
            self.rows(&dated_at_or_below_sql(), &[gap.0, gap.1], limit, &mut out)?;
            // Below every dated row come the undated ones, all of them.
            self.rows(&undated_at_or_below_sql(), &[i64::MAX], limit, &mut out)?;
        } else {
            self.rows(&undated_at_or_below_sql(), &[gap.1], limit, &mut out)?;
        }
        Ok(out)
    }

    /// Up to `limit` rows above `gap`, nearest first.
    fn above(&self, gap: ListKey, limit: usize) -> Result<Vec<DatedRow>> {
        let mut out = Vec::new();
        if gap.0 == UNDATED {
            self.rows(&undated_above_sql(), &[gap.1], limit, &mut out)?;
            // Above every undated row come the dated ones, all of them.
            self.rows(&dated_above_sql(), &[BOTTOM.0, BOTTOM.1], limit, &mut out)?;
        } else {
            self.rows(&dated_above_sql(), &[gap.0, gap.1], limit, &mut out)?;
        }
        Ok(out)
    }

    /// Append to `out` the rows `sql` reads from the place `bound` names (a
    /// key for a dated statement, an id for an undated one), until `out`
    /// holds `limit` rows.
    fn rows(&self, sql: &str, bound: &[i64], limit: usize, out: &mut Vec<DatedRow>) -> Result<()> {
        let Some(wanted) = limit.checked_sub(out.len()).filter(|n| *n > 0) else {
            return Ok(());
        };
        let wanted = i64::try_from(wanted).unwrap_or(i64::MAX);
        let mut params: Vec<&dyn ToSql> = vec![&self.account, &self.mailbox];
        params.extend(bound.iter().map(|value| value as &dyn ToSql));
        params.push(&wanted);
        let mut stmt = self.store.conn().prepare_cached(sql)?;
        let rows = stmt.query_map(params.as_slice(), |row| {
            Ok((row_from_sql(row)?, row.get(16)?))
        })?;
        for row in rows {
            out.push(row.context("reading a window row")?);
        }
        Ok(())
    }

    /// How many rows lie above `gap`.
    fn count_above(&self, gap: ListKey) -> Result<usize> {
        let (account, mailbox) = (self.account, self.mailbox);
        let dated = |key: ListKey| -> Result<i64> {
            self.store
                .cached_row(
                    DATED_ABOVE_COUNT_SQL,
                    (account, mailbox, key.0, key.1),
                    |row| row.get(0),
                )
                .context("counting the dated rows above a window")
        };
        let above = if gap.0 == UNDATED {
            let undated: i64 = self
                .store
                .cached_row(UNDATED_ABOVE_COUNT_SQL, (account, mailbox, gap.1), |row| {
                    row.get(0)
                })
                .context("counting the undated rows above a window")?;
            undated + dated(BOTTOM)?
        } else {
            dated(gap)?
        };
        Ok(usize::try_from(above).unwrap_or(0))
    }
}

/// The dated rows at or below the key `(?3, ?4)`, nearest first, `?5` at most.
fn dated_at_or_below_sql() -> String {
    format!(
        "{} WHERE messages.account = ?1 AND messages.mailbox = ?2 \
           AND (messages.date_sort, messages.id) <= (?3, ?4) \
         ORDER BY messages.date_sort DESC, messages.id DESC LIMIT ?5",
        listing_select()
    )
}

/// The dated rows above the key `(?3, ?4)`, nearest first, `?5` at most.
fn dated_above_sql() -> String {
    format!(
        "{} WHERE messages.account = ?1 AND messages.mailbox = ?2 \
           AND (messages.date_sort, messages.id) > (?3, ?4) \
         ORDER BY messages.date_sort ASC, messages.id ASC LIMIT ?5",
        listing_select()
    )
}

/// The undated rows at or below id `?3`, nearest first, `?4` at most.
fn undated_at_or_below_sql() -> String {
    format!(
        "{} WHERE messages.account = ?1 AND messages.mailbox = ?2 \
           AND messages.date_sort IS NULL AND messages.id <= ?3 \
         ORDER BY messages.date_sort DESC, messages.id DESC LIMIT ?4",
        listing_select()
    )
}

/// The undated rows above id `?3`, nearest first, `?4` at most.
fn undated_above_sql() -> String {
    format!(
        "{} WHERE messages.account = ?1 AND messages.mailbox = ?2 \
           AND messages.date_sort IS NULL AND messages.id > ?3 \
         ORDER BY messages.date_sort ASC, messages.id ASC LIMIT ?4",
        listing_select()
    )
}

/// How many dated rows lie above the key `(?3, ?4)`.
const DATED_ABOVE_COUNT_SQL: &str = "SELECT COUNT(*) FROM messages \
     WHERE account = ?1 AND mailbox = ?2 AND (date_sort, id) > (?3, ?4)";

/// How many undated rows lie above id `?3`.
const UNDATED_ABOVE_COUNT_SQL: &str = "SELECT COUNT(*) FROM messages \
     WHERE account = ?1 AND mailbox = ?2 AND date_sort IS NULL AND id > ?3";

/// The `date_sort` of row `?3` when it is in mailbox `?2` of account `?1`.
const KEY_OF_ID_SQL: &str =
    "SELECT date_sort FROM messages WHERE id = ?3 AND account = ?1 AND mailbox = ?2";

/// The key of the row at index `?3` of the order.
const KEY_AT_SQL: &str = "SELECT date_sort, id FROM messages \
     WHERE account = ?1 AND mailbox = ?2 \
     ORDER BY date_sort DESC, id DESC LIMIT 1 OFFSET ?3";

/// Every statement a window runs, named, with how many parameters it binds
/// (`account`, `mailbox`, then integers), for the query-plan test.
#[cfg(test)]
fn statements() -> Vec<(&'static str, String, usize)> {
    vec![
        ("dated at or below", dated_at_or_below_sql(), 5),
        ("dated above", dated_above_sql(), 5),
        ("undated at or below", undated_at_or_below_sql(), 4),
        ("undated above", undated_above_sql(), 4),
        ("dated count", DATED_ABOVE_COUNT_SQL.to_string(), 4),
        ("undated count", UNDATED_ABOVE_COUNT_SQL.to_string(), 3),
        ("key of id", KEY_OF_ID_SQL.to_string(), 3),
        ("key at", KEY_AT_SQL.to_string(), 3),
        ("filter walk", WALK_SQL.to_string(), 2),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::{ingest_message, IngestInput};
    use crate::parse::FetchedEmail;
    use crate::store::blobs::BlobStore;
    use crate::store::read::list_mailbox_dated;
    use tempfile::TempDir;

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

    /// Ingest one message into `mailbox` of `alice` through the real ingest
    /// path, then give it the `date_sort` the test wants (`None` writes the
    /// `NULL` of a legacy row).
    fn add(fx: &Fixture, mailbox: &str, uid: i64, date_sort: Option<i64>) -> i64 {
        let email = FetchedEmail {
            from: "Ada <ada@example.com>".into(),
            to: "b@example.com".into(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: format!("m{uid}"),
            date: "Mon, 01 Jan 2024 09:00:00 +0000".into(),
            body_text: String::new(),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some(format!("<{mailbox}-{uid}@example.com>")),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        };
        let id = ingest_message(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "alice",
                mailbox,
                uid,
                email: &email,
                raw: None,
            },
        )
        .unwrap()
        .row_id;
        fx.store
            .conn()
            .execute(
                "UPDATE messages SET date_sort = ?1 WHERE id = ?2",
                (date_sort, id),
            )
            .unwrap();
        id
    }

    /// A mailbox whose order the date alone does not decide: ties on one
    /// stamp (broken by id, which runs against the insertion order of the
    /// stamps), the `0` of an unparsable date, pre-1970 stamps below it, and
    /// two undated rows at the bottom. A second mailbox and a second account
    /// interleave their rows, so a statement that forgets either column lists
    /// foreign rows.
    fn mixed(fx: &Fixture) {
        let dates = [
            Some(500),
            Some(100),
            None,
            Some(500),
            Some(0),
            Some(-86_400),
            Some(500),
            Some(100),
            None,
            Some(1_000),
            Some(0),
            Some(-1),
            Some(700),
        ];
        for (n, date) in dates.into_iter().enumerate() {
            let uid = n as i64 + 1;
            add(fx, "inbox", uid, date);
            add(fx, "archive", uid, Some(600));
        }
    }

    fn full(fx: &Fixture, mailbox: &str) -> Vec<ListKey> {
        let (rows, _) = list_mailbox_dated(&fx.store, "alice", mailbox, None).unwrap();
        rows.iter().map(key_of_row).collect()
    }

    fn keys(window: &Window) -> Vec<ListKey> {
        window.rows.iter().map(key_of_row).collect()
    }

    fn window(fx: &Fixture, anchor: Anchor, before: usize, after: usize) -> Window {
        list_window(&fx.store, "alice", "inbox", anchor, before, after).unwrap()
    }

    /// The window's own claims agree with the full listing: its rows are the
    /// listing's run at `position`, and `total`, the edges and the anchor
    /// index follow from that.
    fn assert_consistent(fx: &Fixture, window: &Window) {
        let full = full(fx, "inbox");
        assert_eq!(window.total, full.len());
        let end = window.position + window.rows.len();
        assert!(end <= full.len(), "window past the end: {window:?}");
        assert_eq!(keys(window), full[window.position..end].to_vec());
        assert_eq!(window.at_start(), window.position == 0);
        assert_eq!(window.at_end(), end == full.len());
        let above = full.iter().filter(|key| **key > window.gap).count();
        assert_eq!(window.position + window.anchor_index, above);
    }

    #[test]
    fn list_window_walks_after_cursors_from_the_start_in_listing_order() {
        let fx = fixture();
        mixed(&fx);
        let expected = full(&fx, "inbox");
        assert_eq!(expected.len(), 13);
        // The fixture's order is not the insertion order and not the date
        // order alone: ties at 500 list the higher id first, undated last.
        assert_eq!(expected[0].0, 1_000);
        assert_eq!(expected[12].0, UNDATED);

        let mut walked = Vec::new();
        let mut anchor = Anchor::Start;
        for pages in 1.. {
            // A walk that stops advancing fails here rather than hanging.
            assert!(
                pages <= expected.len() + 1,
                "the walk never reached the end"
            );
            let page = window(&fx, anchor, 0, 3);
            assert_consistent(&fx, &page);
            assert_eq!(page.position, walked.len());
            walked.extend(keys(&page));
            if page.at_end() {
                break;
            }
            anchor = Anchor::Gap(page.after_gap());
        }
        assert_eq!(walked, expected);
    }

    #[test]
    fn list_window_walks_before_cursors_from_the_end_in_reverse() {
        let fx = fixture();
        mixed(&fx);
        let expected = full(&fx, "inbox");

        let mut walked: Vec<ListKey> = Vec::new();
        let mut anchor = Anchor::End;
        for pages in 1.. {
            assert!(
                pages <= expected.len() + 1,
                "the climb never reached the start"
            );
            let page = window(&fx, anchor, 4, 0);
            assert_consistent(&fx, &page);
            assert_eq!(page.anchor_index, page.rows.len());
            assert_eq!(
                page.position + page.rows.len() + walked.len(),
                expected.len()
            );
            walked.extend(keys(&page).into_iter().rev());
            if page.at_start() {
                break;
            }
            anchor = Anchor::Gap(page.before_gap());
        }
        let reversed: Vec<ListKey> = expected.into_iter().rev().collect();
        assert_eq!(walked, reversed);
    }

    #[test]
    fn list_window_reads_rows_on_both_sides_of_an_anchored_row() {
        let fx = fixture();
        mixed(&fx);
        let expected = full(&fx, "inbox");
        let target = expected[6];

        let page = window(
            &fx,
            Anchor::Row {
                id: target.1,
                fallback: None,
            },
            2,
            3,
        );
        assert_consistent(&fx, &page);
        assert_eq!(page.anchor_index, 2);
        assert_eq!(page.position, 4);
        assert_eq!(keys(&page), expected[4..9].to_vec());
        assert_eq!(key_of_row(&page.rows[page.anchor_index]), target);
    }

    #[test]
    fn list_window_keeps_an_anchored_row_in_place_after_an_insert_above_it() {
        let fx = fixture();
        mixed(&fx);
        let target = full(&fx, "inbox")[5];
        let anchor = Anchor::Row {
            id: target.1,
            fallback: None,
        };
        let first = window(&fx, anchor, 2, 2);
        add(&fx, "inbox", 100, Some(2_000));
        let second = window(&fx, anchor, 2, 2);

        assert_consistent(&fx, &second);
        assert_eq!(keys(&second), keys(&first));
        assert_eq!(second.anchor_index, first.anchor_index);
        assert_eq!(second.position, first.position + 1);
        assert_eq!(second.total, first.total + 1);
        // A cursor names a gap, so the page below it is the same page too.
        let below = window(&fx, Anchor::Gap(first.after_gap()), 0, 3);
        assert_eq!(below.position, first.position + first.rows.len() + 1);
    }

    #[test]
    fn list_window_answers_a_missing_row_around_the_place_it_held() {
        let fx = fixture();
        mixed(&fx);
        let expected = full(&fx, "inbox");
        let gone = expected[7];
        fx.store
            .conn()
            .execute("DELETE FROM messages WHERE id = ?1", [gone.1])
            .unwrap();

        let held = window(
            &fx,
            Anchor::Row {
                id: gone.1,
                fallback: Some(gone),
            },
            2,
            2,
        );
        assert_consistent(&fx, &held);
        assert_eq!(held.position, 5);
        assert_eq!(held.anchor_index, 2);
        assert_eq!(keys(&held), [&expected[5..7], &expected[8..10]].concat());

        let unknown = window(
            &fx,
            Anchor::Row {
                id: gone.1,
                fallback: None,
            },
            2,
            2,
        );
        assert_consistent(&fx, &unknown);
        assert_eq!(unknown.position, 0);
        assert_eq!(unknown.anchor_index, 0);

        // A row of another mailbox is missing from this one, not found.
        let foreign = full(&fx, "archive")[0];
        let elsewhere = window(
            &fx,
            Anchor::Row {
                id: foreign.1,
                fallback: None,
            },
            0,
            2,
        );
        assert_eq!(elsewhere.position, 0);
        assert!(keys(&elsewhere).iter().all(|key| key.1 != foreign.1));
    }

    #[test]
    fn list_window_edges_read_the_first_and_last_rows() {
        let fx = fixture();
        mixed(&fx);
        let expected = full(&fx, "inbox");

        let start = window(&fx, Anchor::Start, 5, 3);
        assert_consistent(&fx, &start);
        assert_eq!(start.anchor_index, 0);
        assert_eq!(keys(&start), expected[..3].to_vec());
        assert!(start.at_start() && !start.at_end());

        let end = window(&fx, Anchor::End, 3, 5);
        assert_consistent(&fx, &end);
        assert_eq!(end.anchor_index, 3);
        assert_eq!(end.position, 10);
        assert_eq!(keys(&end), expected[10..].to_vec());
        assert!(end.at_end() && !end.at_start());
    }

    #[test]
    fn list_window_positions_count_the_rows_before_the_first() {
        let fx = fixture();
        mixed(&fx);
        let expected = full(&fx, "inbox");
        for p in 0..expected.len() as u64 {
            let page = window(&fx, Anchor::Position(p), 2, 2);
            assert_consistent(&fx, &page);
            assert_eq!(
                key_of_row(&page.rows[page.anchor_index]),
                expected[p as usize]
            );
            assert_eq!(page.position, (p as usize).saturating_sub(2));
        }
        for p in [expected.len() as u64, 1 << 40, u64::MAX] {
            let page = window(&fx, Anchor::Position(p), 2, 2);
            assert_consistent(&fx, &page);
            assert_eq!(page.gap, BOTTOM);
            assert_eq!(page.position, expected.len() - 2);
            assert!(page.at_end());
        }
    }

    #[test]
    fn list_window_dates_open_at_the_newest_row_on_or_before_them() {
        let fx = fixture();
        mixed(&fx);
        let expected = full(&fx, "inbox");
        // 500 is the stamp of three tied rows: the window opens at the first
        // of them, with the 700 above.
        let page = window(&fx, Anchor::Date(500), 1, 3);
        assert_consistent(&fx, &page);
        assert_eq!(key_of_row(&page.rows[0]).0, 700);
        assert!(keys(&page)[1..].iter().all(|key| key.0 == 500));
        // Between stamps, before every stamp, after every stamp.
        let gap = window(&fx, Anchor::Date(99), 0, 1);
        assert_eq!(keys(&gap)[0].0, 0);
        let first = window(&fx, Anchor::Date(i64::MAX), 0, 1);
        assert_eq!(keys(&first), expected[..1].to_vec());
        let old = window(&fx, Anchor::Date(-100_000), 1, 1);
        assert_consistent(&fx, &old);
        assert_eq!(keys(&old)[1].0, UNDATED);
    }

    #[test]
    fn list_window_reads_nothing_from_an_empty_mailbox() {
        let fx = fixture();
        mixed(&fx);
        let anchors = [
            Anchor::Start,
            Anchor::End,
            Anchor::Gap((5, 5)),
            Anchor::Row {
                id: 1,
                fallback: Some((500, 1)),
            },
            Anchor::Position(0),
            Anchor::Position(7),
            Anchor::Date(0),
        ];
        for anchor in anchors {
            let page = list_window(&fx.store, "alice", "drafts", anchor, 10, 10).unwrap();
            assert!(page.rows.is_empty(), "{anchor:?}");
            assert_eq!((page.total, page.position, page.anchor_index), (0, 0, 0));
            assert!(page.at_start() && page.at_end());
        }
    }

    #[test]
    fn list_window_takes_any_gap_without_panicking() {
        let fx = fixture();
        mixed(&fx);
        let extremes = [
            i64::MIN,
            i64::MIN + 1,
            UNDATED - 1,
            UNDATED,
            UNDATED + 1,
            -1,
            0,
            1,
            i64::MAX - 1,
            i64::MAX,
        ];
        for date in extremes {
            for id in extremes {
                let page = window(&fx, Anchor::Gap((date, id)), 3, 3);
                assert_consistent(&fx, &page);
            }
            let page = window(&fx, Anchor::Date(date), 3, 3);
            assert_consistent(&fx, &page);
        }
        let none = window(&fx, Anchor::Start, 0, 0);
        assert!(none.rows.is_empty());
        assert_eq!(none.before_gap(), TOP);
    }

    /// Every statement a window runs seeks and walks `messages_list`: no
    /// temp-B-tree sort and no scan of the table.
    #[test]
    fn list_window_statements_are_served_by_the_messages_list_index() {
        let fx = fixture();
        mixed(&fx);
        for (name, sql, arity) in statements() {
            let mut stmt = fx
                .store
                .conn()
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let params: Vec<rusqlite::types::Value> = [
                rusqlite::types::Value::Text("alice".into()),
                rusqlite::types::Value::Text("inbox".into()),
                rusqlite::types::Value::Integer(500),
                rusqlite::types::Value::Integer(7),
                rusqlite::types::Value::Integer(10),
            ]
            .into_iter()
            .take(arity)
            .collect();
            let plan: Vec<String> = stmt
                .query_map(rusqlite::params_from_iter(params), |row| row.get(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            let plan = plan.join("\n");
            let messages: Vec<&str> = plan
                .lines()
                .filter(|line| line.contains("messages ") || line.ends_with("messages"))
                .collect();
            assert!(
                messages
                    .iter()
                    .all(|line| line.contains("messages_list")
                        || line.contains("INTEGER PRIMARY KEY")),
                "{name} must read messages through messages_list, got:\n{plan}"
            );
            assert!(
                !plan.to_uppercase().contains("TEMP B-TREE"),
                "{name} must not sort in a temp B-tree, got:\n{plan}"
            );
        }
    }

    /// The rows of `inbox` a test filter keeps: every row whose id is not a
    /// multiple of three, so kept and dropped rows interleave across ties,
    /// the `0` stamps and the undated rows.
    fn kept(row: &FilterRow<'_>) -> bool {
        row.id % 3 != 0
    }

    fn filtered_full(fx: &Fixture) -> Vec<ListKey> {
        full(fx, "inbox")
            .into_iter()
            .filter(|key| key.1 % 3 != 0)
            .collect()
    }

    fn filtered(fx: &Fixture, anchor: Anchor, before: usize, after: usize) -> Filtered {
        filtered_window(
            &fx.store, "alice", "inbox", anchor, before, after, &mut kept,
        )
        .unwrap()
    }

    /// A filtered window's claims agree with the filtered full listing:
    /// its rows are that listing's run at `position`, `total` its length, and
    /// the mailbox's own total rides beside it.
    fn assert_filtered_consistent(fx: &Fixture, got: &Filtered) {
        let full = filtered_full(fx);
        let window = &got.window;
        assert_eq!(
            got.mailbox_total,
            super::super::read::list_mailbox_dated(&fx.store, "alice", "inbox", None)
                .unwrap()
                .0
                .len()
        );
        assert_eq!(window.total, full.len());
        let end = window.position + window.rows.len();
        assert!(end <= full.len(), "window past the end: {window:?}");
        assert_eq!(keys(window), full[window.position..end].to_vec());
        assert_eq!(window.at_end(), end == full.len());
        let above = full.iter().filter(|key| **key > window.gap).count();
        assert_eq!(window.position + window.anchor_index, above);
    }

    /// Walking a filtered window's cursors from either edge lists exactly the
    /// filtered listing, in order and reversed.
    #[test]
    fn window_filter_cursor_walks_list_the_filtered_listing() {
        let fx = fixture();
        mixed(&fx);
        let want = filtered_full(&fx);
        assert!(want.len() > 3 && want.len() < full(&fx, "inbox").len());

        let mut walked = Vec::new();
        let mut got = filtered(&fx, Anchor::Start, 0, 2);
        loop {
            assert_filtered_consistent(&fx, &got);
            walked.extend(keys(&got.window));
            if got.window.at_end() {
                break;
            }
            got = filtered(&fx, Anchor::Gap(got.window.after_gap()), 0, 2);
        }
        assert_eq!(walked, want);

        let mut walked = Vec::new();
        let mut got = filtered(&fx, Anchor::End, 2, 0);
        loop {
            assert_filtered_consistent(&fx, &got);
            walked.splice(0..0, keys(&got.window));
            if got.window.at_start() {
                break;
            }
            got = filtered(&fx, Anchor::Gap(got.window.before_gap()), 2, 0);
        }
        assert_eq!(walked, want);
    }

    /// Every anchor form places a filtered window in the filtered order: a
    /// position counts kept rows, and a row the filter drops anchors at the
    /// place it holds.
    #[test]
    fn window_filter_anchors_place_the_window_in_the_filtered_order() {
        let fx = fixture();
        mixed(&fx);
        let all = full(&fx, "inbox");
        let want = filtered_full(&fx);
        let dropped = *all.iter().find(|key| key.1 % 3 == 0).unwrap();
        let anchors = [
            Anchor::Start,
            Anchor::End,
            Anchor::Position(0),
            Anchor::Position(2),
            Anchor::Position(want.len() as u64),
            Anchor::Position(u64::MAX),
            Anchor::Date(500),
            Anchor::Date(-1),
            Anchor::Row {
                id: want[1].1,
                fallback: None,
            },
            Anchor::Row {
                id: dropped.1,
                fallback: None,
            },
            Anchor::Row {
                id: 999_999,
                fallback: Some(want[2]),
            },
            Anchor::Gap(TOP),
            Anchor::Gap(BOTTOM),
            Anchor::Gap((i64::MIN, i64::MIN)),
        ];
        for anchor in anchors {
            for (before, after) in [(0, 0), (1, 1), (3, 0), (0, 3), (50, 50)] {
                let got = filtered(&fx, anchor, before, after);
                assert_filtered_consistent(&fx, &got);
                assert!(got.window.rows.len() <= before + after, "{anchor:?}");
            }
        }

        let got = filtered(&fx, Anchor::Position(2), 0, 1);
        assert_eq!(keys(&got.window), vec![want[2]]);
        assert_eq!(got.window.position, 2);

        let got = filtered(
            &fx,
            Anchor::Row {
                id: want[1].1,
                fallback: None,
            },
            1,
            1,
        );
        assert_eq!(keys(&got.window), vec![want[0], want[1]]);
        assert_eq!(got.window.anchor_index, 1);

        let got = filtered(
            &fx,
            Anchor::Row {
                id: dropped.1,
                fallback: None,
            },
            0,
            1,
        );
        assert_eq!(
            got.window.gap, dropped,
            "a dropped row anchors at its place"
        );
    }

    /// The filtered ids are the filtered listing's, in order, with the
    /// mailbox's own total; a filter that keeps nothing lists nothing, and
    /// one that keeps everything lists the mailbox.
    #[test]
    fn window_filter_ids_are_the_filtered_listing_in_order() {
        let fx = fixture();
        mixed(&fx);
        let all = full(&fx, "inbox");
        let (ids, total) = filtered_ids(&fx.store, "alice", "inbox", &mut kept).unwrap();
        let want: Vec<i64> = filtered_full(&fx).iter().map(|key| key.1).collect();
        assert_eq!((ids, total), (want, all.len()));

        let (ids, total) = filtered_ids(&fx.store, "alice", "inbox", &mut |_| false).unwrap();
        assert_eq!((ids.len(), total), (0, all.len()));
        let (ids, _) = filtered_ids(&fx.store, "alice", "inbox", &mut |_| true).unwrap();
        assert_eq!(ids, all.iter().map(|key| key.1).collect::<Vec<_>>());

        let got = filtered_window(
            &fx.store,
            "alice",
            "inbox",
            Anchor::Start,
            5,
            5,
            &mut |_| false,
        )
        .unwrap();
        assert!(got.window.rows.is_empty());
        assert_eq!((got.window.total, got.mailbox_total), (0, all.len()));
        assert!(got.window.at_start() && got.window.at_end());
    }

    /// The walk a filter reads hands the predicate each row's own fields,
    /// `NULL` read as empty.
    #[test]
    fn window_filter_walk_hands_each_row_its_fields() {
        let fx = fixture();
        let id = add(&fx, "inbox", 1, Some(10));
        fx.store
            .conn()
            .execute(
                "UPDATE messages SET flags = '\\Flagged \\Seen', to_ = NULL WHERE id = ?1",
                [id],
            )
            .unwrap();
        let mut seen = Vec::new();
        filtered_ids(&fx.store, "alice", "inbox", &mut |row| {
            seen.push((
                row.id,
                row.subject.to_string(),
                row.from.to_string(),
                row.to.to_string(),
                row.date_display.to_string(),
                row.flags().flagged,
                row.message_id.to_string(),
            ));
            true
        })
        .unwrap();
        assert_eq!(
            seen,
            vec![(
                id,
                "m1".to_string(),
                "Ada <ada@example.com>".to_string(),
                String::new(),
                "Mon, 01 Jan 2024 09:00:00 +0000".to_string(),
                true,
                "<inbox-1@example.com>".to_string(),
            )]
        );
    }

    /// A row read by id is the row a window reads, `date_sort` with it, and
    /// says whether its mailbox holds a twin; an id the store does not hold
    /// is `None`.
    #[test]
    fn list_patch_row_by_id_is_the_window_row_with_its_twin_bit() {
        let fx = fixture();
        mixed(&fx);
        let window = list_window(&fx.store, "alice", "inbox", Anchor::Start, 0, 100).unwrap();
        for dated in &window.rows {
            let (read, twin) = dated_row_by_id(&fx.store, dated.0.id, &dated.0.message_id)
                .unwrap()
                .unwrap();
            assert_eq!(read, *dated);
            assert!(!twin);
        }

        // A second copy of row `first`'s Message-ID, stored without its
        // angle brackets, in the same mailbox.
        let first = &window.rows[0].0;
        let copy = add(&fx, "inbox", 900, Some(5));
        fx.store
            .conn()
            .execute(
                "UPDATE messages SET message_id = ?1 WHERE id = ?2",
                (crate::selector::message_key(&first.message_id), copy),
            )
            .unwrap();
        let (_, twin) = dated_row_by_id(&fx.store, first.id, &first.message_id)
            .unwrap()
            .unwrap();
        assert!(twin, "the mailbox holds a second copy");

        assert!(dated_row_by_id(&fx.store, 999_999, "<none@x>")
            .unwrap()
            .is_none());
    }

    /// The read by id seeks the primary key and probes the twin on
    /// `messages_message_id`: no scan of `messages`, whatever the mailbox
    /// holds.
    #[test]
    fn list_patch_row_by_id_seeks_the_primary_key() {
        let fx = fixture();
        mixed(&fx);
        let mut stmt = fx
            .store
            .conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {}", row_by_id_sql()))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map((7, "x@example.com"), |row| row.get(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan = plan.join("\n");
        for line in plan.lines() {
            assert!(
                !line.starts_with("SCAN messages") && !line.starts_with("SCAN twin"),
                "the read by id must not scan messages, got:\n{plan}"
            );
        }
        assert!(
            plan.contains("INTEGER PRIMARY KEY"),
            "the read by id must seek the row id, got:\n{plan}"
        );
        assert!(
            plan.contains("messages_message_id"),
            "the twin probe must use messages_message_id, got:\n{plan}"
        );
    }
}
