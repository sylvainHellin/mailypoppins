//! How many rows each mailbox holds, kept by triggers on `messages` so a
//! `list.patch` reads its `total` in one primary-key lookup rather than a
//! count over the mailbox (D3b fix pass): a count costs about 2 ms at 50,000
//! rows and grows with the mailbox.
//!
//! The table and its three triggers are created together, with a backfill
//! from `messages`, by [`ensure`] on every open; a store that lacks any of the
//! four (a file an older build created, or one a test took apart) gets all
//! four rebuilt from scratch in one transaction, so the counts never start
//! from a partial set. The triggers run in the transaction of the write that
//! fires them, which keeps each count equal to `COUNT(*)` at every commit.

use std::collections::HashSet;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};

use super::Store;

/// The table: `(account, mailbox) -> total`.
pub const TABLE: &str = "mailbox_totals";

const TRIGGERS: [&str; 3] = [
    "mailbox_totals_insert",
    "mailbox_totals_delete",
    "mailbox_totals_move",
];

/// Create the table, its triggers and its counts when any of them is
/// missing from `present`, the names of the tables and triggers the store
/// holds; nothing is written on a store that has all four.
pub fn ensure(conn: &Connection, present: &HashSet<String>) -> Result<()> {
    if present.contains(TABLE) && TRIGGERS.iter().all(|name| present.contains(*name)) {
        return Ok(());
    }
    let [insert, delete, moved] = TRIGGERS;
    conn.execute_batch(&format!(
        "BEGIN IMMEDIATE;
         DROP TRIGGER IF EXISTS {insert};
         DROP TRIGGER IF EXISTS {delete};
         DROP TRIGGER IF EXISTS {moved};
         DROP TABLE IF EXISTS {TABLE};
         CREATE TABLE {TABLE} (
             account TEXT NOT NULL,
             mailbox TEXT NOT NULL,
             total   INTEGER NOT NULL,
             PRIMARY KEY (account, mailbox)
         ) WITHOUT ROWID;
         INSERT INTO {TABLE} (account, mailbox, total)
             SELECT account, mailbox, COUNT(*) FROM messages GROUP BY account, mailbox;
         CREATE TRIGGER {insert} AFTER INSERT ON messages
         BEGIN
             INSERT INTO {TABLE} (account, mailbox, total) VALUES (NEW.account, NEW.mailbox, 1)
                 ON CONFLICT (account, mailbox) DO UPDATE SET total = total + 1;
         END;
         CREATE TRIGGER {delete} AFTER DELETE ON messages
         BEGIN
             UPDATE {TABLE} SET total = total - 1
                 WHERE account = OLD.account AND mailbox = OLD.mailbox;
         END;
         CREATE TRIGGER {moved} AFTER UPDATE OF account, mailbox ON messages
             WHEN OLD.account IS NOT NEW.account OR OLD.mailbox IS NOT NEW.mailbox
         BEGIN
             UPDATE {TABLE} SET total = total - 1
                 WHERE account = OLD.account AND mailbox = OLD.mailbox;
             INSERT INTO {TABLE} (account, mailbox, total) VALUES (NEW.account, NEW.mailbox, 1)
                 ON CONFLICT (account, mailbox) DO UPDATE SET total = total + 1;
         END;
         COMMIT;"
    ))
    .context("building the mailbox totals")
}

/// How many rows `account`/`mailbox` holds, as `COUNT(*)` would answer.
///
/// The triggers live in the file and fire for every build's writes, so a
/// count drifts only through a write they do not see: a count row edited or
/// deleted by hand or by another tool, `messages` written while a trigger is
/// dropped (`ensure` rebuilds the set only on the next open), or writes after
/// an open whose `ensure` failed on a table missing a trigger, which the
/// open only warns about. A negative count, or no count for a mailbox that
/// holds rows, answers 0 and logs a warning; a count too high is not seen.
/// Only a missing count costs a second read, an indexed probe of `messages`;
/// a present one costs the one lookup.
pub fn total(store: &Store, account: &str, mailbox: &str) -> Result<u64> {
    let total: Option<i64> = store
        .cached_row(
            "SELECT total FROM mailbox_totals WHERE account = ?1 AND mailbox = ?2",
            (account, mailbox),
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("reading the total of {account}/{mailbox}"))?;
    match total {
        Some(total) => Ok(u64::try_from(total).unwrap_or_else(|_| {
            log::warn!(
                "[mailbox_totals] {account}/{mailbox} counts {total} rows; \
                 the totals drifted from the store, answering 0"
            );
            0
        })),
        None => {
            let holds_rows: bool = store
                .cached_row(
                    "SELECT EXISTS (SELECT 1 FROM messages WHERE account = ?1 AND mailbox = ?2)",
                    (account, mailbox),
                    |row| row.get(0),
                )
                .with_context(|| format!("probing the rows of {account}/{mailbox}"))?;
            if holds_rows {
                log::warn!(
                    "[mailbox_totals] {account}/{mailbox} holds rows but has no total; \
                     the totals drifted from the store, answering 0"
                );
            }
            Ok(0)
        }
    }
}

/// Every mailbox of `account` the totals hold a count for, emptied ones
/// included, in name order: the mailboxes a write that cannot name its rows
/// resets.
pub fn mailboxes(store: &Store, account: &str) -> Result<Vec<String>> {
    let mut statement = store
        .conn()
        .prepare_cached("SELECT mailbox FROM mailbox_totals WHERE account = ?1 ORDER BY mailbox")
        .context("preparing the read of the mailboxes with a total")?;
    let rows = statement
        .query_map([account], |row| row.get(0))
        .with_context(|| format!("reading the mailboxes of {account}"))?;
    rows.collect::<rusqlite::Result<Vec<String>>>()
        .with_context(|| format!("reading the mailboxes of {account}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(store: &Store, account: &str, mailbox: &str) -> u64 {
        let n: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE account = ?1 AND mailbox = ?2",
                [account, mailbox],
                |row| row.get(0),
            )
            .unwrap();
        n as u64
    }

    fn insert(store: &Store, mailbox: &str, uid: i64) {
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id) VALUES ('a', ?1, ?2, ?3)",
                rusqlite::params![mailbox, uid, format!("<m{uid}@x>")],
            )
            .unwrap();
    }

    /// Inserts, moves, a move within one mailbox and deletes keep every
    /// total equal to a count, and a store that lost the table gets it back
    /// with the counts it holds.
    #[test]
    fn mailbox_totals_follow_every_write_and_heal() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        for uid in 1..=5 {
            insert(&store, "inbox", uid);
        }
        insert(&store, "later", 6);
        let conn = store.conn();
        conn.execute(
            "UPDATE messages SET mailbox = 'later' WHERE uid IN (1, 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET flags = '\\Seen', uid = uid + 100 WHERE uid = 3",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM messages WHERE uid = 6", [])
            .unwrap();
        for mailbox in ["inbox", "later", "archive"] {
            assert_eq!(
                total(&store, "a", mailbox).unwrap(),
                count(&store, "a", mailbox)
            );
        }
        assert_eq!(total(&store, "a", "inbox").unwrap(), 3);

        conn.execute_batch("DROP TRIGGER mailbox_totals_move")
            .unwrap();
        crate::store::schema::ensure_additive_tables(conn).unwrap();
        conn.execute("UPDATE messages SET mailbox = 'inbox' WHERE uid = 1", [])
            .unwrap();
        for mailbox in ["inbox", "later"] {
            assert_eq!(
                total(&store, "a", mailbox).unwrap(),
                count(&store, "a", mailbox)
            );
        }
    }

    /// A total the triggers no longer keep is logged: a missing row for a
    /// mailbox that holds rows, and a negative count. A present count and
    /// a mailbox with neither rows nor a total log nothing.
    #[test]
    fn mailbox_totals_log_a_missing_or_negative_total() {
        // Installs the logger before anything here logs.
        crate::test_log::warnings("mailypoppins::store::mailbox_totals");
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let account = "totals-drift";
        let conn = store.conn();
        for (mailbox, uid) in [("kept", 1), ("lost", 2), ("negative", 3)] {
            conn.execute(
                "INSERT INTO messages (account, mailbox, uid, message_id) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![account, mailbox, uid, format!("<d{uid}@x>")],
            )
            .unwrap();
        }
        conn.execute(
            "DELETE FROM mailbox_totals WHERE account = ?1 AND mailbox = 'lost'",
            [account],
        )
        .unwrap();
        conn.execute(
            "UPDATE mailbox_totals SET total = -2 WHERE account = ?1 AND mailbox = 'negative'",
            [account],
        )
        .unwrap();
        let logged = |mailbox: &str| {
            crate::test_log::warnings("mailypoppins::store::mailbox_totals")
                .into_iter()
                .filter(|line| line.contains(&format!("{account}/{mailbox}")))
                .count()
        };

        assert_eq!(total(&store, account, "kept").unwrap(), 1);
        assert_eq!(total(&store, account, "empty").unwrap(), 0);
        assert_eq!(total(&store, account, "lost").unwrap(), 0);
        assert_eq!(total(&store, account, "negative").unwrap(), 0);
        assert_eq!(logged("kept"), 0);
        assert_eq!(logged("empty"), 0);
        assert_eq!(logged("lost"), 1);
        assert_eq!(logged("negative"), 1);
    }
}
