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
/// missing; nothing is written on a store that has all four.
pub fn ensure(conn: &Connection) -> Result<()> {
    let present: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE (type = 'table' AND name = ?1) \
             OR (type = 'trigger' AND name IN (?2, ?3, ?4))",
            [TABLE, TRIGGERS[0], TRIGGERS[1], TRIGGERS[2]],
            |row| row.get(0),
        )
        .context("looking up the mailbox totals")?;
    if present == 4 {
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
pub fn total(store: &Store, account: &str, mailbox: &str) -> Result<u64> {
    let total: Option<i64> = store
        .cached_row(
            "SELECT total FROM mailbox_totals WHERE account = ?1 AND mailbox = ?2",
            (account, mailbox),
            |row| row.get(0),
        )
        .optional()
        .with_context(|| format!("reading the total of {account}/{mailbox}"))?;
    Ok(total.and_then(|t| u64::try_from(t).ok()).unwrap_or(0))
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
        ensure(conn).unwrap();
        conn.execute("UPDATE messages SET mailbox = 'inbox' WHERE uid = 1", [])
            .unwrap();
        for mailbox in ["inbox", "later"] {
            assert_eq!(
                total(&store, "a", mailbox).unwrap(),
                count(&store, "a", mailbox)
            );
        }
    }
}
