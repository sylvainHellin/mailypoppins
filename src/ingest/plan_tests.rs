//! What one ingest costs the database, and how SQLite plans each statement
//! the per-message path runs: a first sync of a large mailbox must not slow
//! down as the mailbox fills.
//!
//! Wall time is noise on a loaded machine, so the cost is counted in SQLite
//! virtual-machine steps (a progress handler called on every opcode), and the
//! statements are the ones SQLite itself reports running (a statement trace),
//! so a statement added to the path later is audited without naming it here.

use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_uint, c_void};

use rusqlite::{ffi, Connection};

use super::*;
use crate::parse::AttachmentData;

thread_local! {
    static STEPS: Cell<u64> = const { Cell::new(0) };
    static TRACED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn count_step(_: *mut c_void) -> c_int {
    STEPS.with(|steps| steps.set(steps.get() + 1));
    0
}

unsafe extern "C" fn record_statement(
    mask: c_uint,
    _: *mut c_void,
    _: *mut c_void,
    sql: *mut c_void,
) -> c_int {
    if mask == ffi::SQLITE_TRACE_STMT as c_uint && !sql.is_null() {
        // SAFETY: for SQLITE_TRACE_STMT the fourth argument is the statement's
        // unexpanded SQL, a NUL-terminated string valid for the callback.
        let text = unsafe { CStr::from_ptr(sql as *const c_char) }
            .to_string_lossy()
            .into_owned();
        TRACED.with(|traced| traced.borrow_mut().push(text));
    }
    0
}

/// Count the VM steps `conn` runs while `work` runs.
fn steps_of(conn: &Connection, work: impl FnOnce()) -> u64 {
    STEPS.with(|steps| steps.set(0));
    // SAFETY: the handle outlives both calls, and the handler is removed
    // before this returns; it touches only this thread's counter.
    unsafe {
        ffi::sqlite3_progress_handler(conn.handle(), 1, Some(count_step), std::ptr::null_mut());
    }
    work();
    unsafe {
        ffi::sqlite3_progress_handler(conn.handle(), 0, None, std::ptr::null_mut());
    }
    STEPS.with(Cell::get)
}

/// Every statement `conn` starts while `work` runs, in order.
fn statements_of(conn: &Connection, work: impl FnOnce()) -> Vec<String> {
    TRACED.with(|traced| traced.borrow_mut().clear());
    // SAFETY: as in `steps_of`; the trace callback is removed before return.
    unsafe {
        ffi::sqlite3_trace_v2(
            conn.handle(),
            ffi::SQLITE_TRACE_STMT as c_uint,
            Some(record_statement),
            std::ptr::null_mut(),
        );
    }
    work();
    unsafe {
        ffi::sqlite3_trace_v2(conn.handle(), 0, None, std::ptr::null_mut());
    }
    TRACED.with(|traced| std::mem::take(&mut *traced.borrow_mut()))
}

/// `EXPLAIN QUERY PLAN` of `sql`, one detail line per plan node.
fn plan_of(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap_or_else(|e| panic!("planning {sql}: {e}"));
    // Unbound parameters plan as NULL, which is what a store without
    // statistics plans any value as.
    let mut rows = stmt.raw_query();
    let mut out = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        out.push(row.get::<_, String>(3).unwrap());
    }
    out
}

/// The tables whose size grows with the mailbox or the account.
const GROWING: [&str; 4] = ["messages", "message_blobs", "blobs", "ingest_failures"];

/// Why the plan line `detail` walks a whole mailbox or account, or `None`.
///
/// A `SCAN` of a growing table reads all of it. A `SEARCH` of `messages`
/// constrained on `account` and `mailbox` alone reads a whole mailbox (or a
/// whole account), which is the walk `rebindable_row` did on every new
/// message before its predicate kept the planner off that prefix.
fn walks_a_mailbox(detail: &str) -> Option<String> {
    let mut words = detail.split_whitespace();
    let verb = words.next()?;
    let table = words.next()?;
    if !GROWING.contains(&table) {
        return None;
    }
    match verb {
        "SCAN" => Some(format!("scans {table}")),
        "SEARCH" if table == "messages" => {
            let constraints = detail.rsplit_once('(')?.1.trim_end_matches(')');
            let columns: Vec<&str> = constraints
                .split(" AND ")
                .map(|c| c.split(['=', '<', '>']).next().unwrap_or("").trim())
                .collect();
            columns
                .iter()
                .all(|c| *c == "account" || *c == "mailbox")
                .then(|| format!("searches messages by {constraints} alone"))
        }
        _ => None,
    }
}

fn email(subject: &str, message_id: &str) -> FetchedEmail {
    FetchedEmail {
        from: "a@example.com".into(),
        to: "b@example.com".into(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: subject.into(),
        date: "Mon, 01 Jan 2024 12:00:00 +0000".into(),
        body_text: format!("body of {subject}"),
        html_body: None,
        has_attachments: false,
        server_has_attachments: None,
        message_id: Some(message_id.into()),
        attachments: Vec::new(),
        flags: MessageFlags::default(),
        calendar_ics: None,
        event: None,
    }
}

fn ingest(store: &Store, blobs: &BlobStore, mailbox: &str, uid: i64, email: &FetchedEmail) {
    ingest_message(
        store,
        blobs,
        &IngestInput {
            account: "acct",
            mailbox,
            uid,
            email,
            raw: None,
        },
    )
    .unwrap();
}

/// `rows` messages in `acct/Bulk` on UIDs 1..=rows, each its own thread,
/// written straight into the table: the rows the planner and the index walk
/// see, without paying an ingest per row to build them.
fn fill(store: &Store, mailbox: &str, rows: i64) {
    store
        .conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
             INSERT INTO messages (account, mailbox, uid, message_id, thread_id, date_sort)
             SELECT 'acct', ?1, i, '<fill-' || ?1 || '-' || i || '@x>',
                    '<fill-' || ?1 || '-' || i || '@x>', 1700000000 + i
             FROM n",
            rusqlite::params![mailbox, rows],
        )
        .unwrap();
}

/// The mean VM steps of ingesting one new message into a mailbox that
/// already holds `rows`.
fn steps_per_new_message(rows: i64) -> u64 {
    const SAMPLES: i64 = 10;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
    let blobs = BlobStore::new(dir.path().join("blobs"));
    fill(&store, "Bulk", rows);
    fill(&store, "inbox", 200);
    // One first, so a sample does not pay for creating the blob directories.
    ingest(&store, &blobs, "Bulk", rows + 1, &email("warm", "<warm@x>"));
    let steps = steps_of(store.conn(), || {
        for k in 0..SAMPLES {
            let mid = format!("<new-{k}@x>");
            ingest(&store, &blobs, "Bulk", rows + 2 + k, &email("new", &mid));
        }
    });
    steps / SAMPLES as u64
}

/// The cost of ingesting a new message does not grow with the mailbox it
/// goes into. It did: `rebindable_row` was planned as a walk of every row of
/// the mailbox through its `(account, mailbox)` prefix, once per new
/// message, so a first sync was quadratic.
#[test]
fn a_new_message_costs_the_same_in_a_large_mailbox_as_in_a_small_one() {
    let small = steps_per_new_message(1_000);
    let medium = steps_per_new_message(5_000);
    let large = steps_per_new_message(20_000);
    eprintln!("VM steps per new message: 1000 -> {small}, 5000 -> {medium}, 20000 -> {large}");
    assert!(
        large * 2 <= small * 3,
        "a new message costs {large} steps at 20000 rows against {small} at 1000"
    );
}

/// The mean VM steps of ingesting one new message into a mailbox that
/// already holds `rows`, when `copies` rows of another mailbox of the
/// account carry its Message-ID and its headers name a stored parent: the
/// shape that runs the copies count and the copies move of
/// `gather_into_thread`.
fn steps_per_new_copy(rows: i64, copies: i64) -> u64 {
    const SAMPLES: i64 = 10;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
    let blobs = BlobStore::new(dir.path().join("blobs"));
    fill(&store, "Bulk", rows);
    fill(&store, "inbox", 200);
    ingest(
        &store,
        &blobs,
        "inbox",
        1_000,
        &email("parent", "<parent@x>"),
    );
    for k in 0..=SAMPLES {
        store
            .conn()
            .execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
                 INSERT INTO messages (account, mailbox, uid, message_id, thread_id)
                 SELECT 'acct', 'archive', ?1 * 1000 + i, '<copy-' || ?1 || '@x>',
                        '<elsewhere-' || ?1 || '@x>'
                 FROM n",
                rusqlite::params![k, copies],
            )
            .unwrap();
    }
    let hints = ThreadHints {
        in_reply_to: Some("<parent@x>".into()),
        references: Some("<parent@x>".into()),
        conversation_id: None,
    };
    let copy = |k: i64| {
        let email = email("copy", &format!("<copy-{k}@x>"));
        ingest_message_threaded(
            &store,
            &blobs,
            &IngestInput {
                account: "acct",
                mailbox: "Bulk",
                uid: rows + 1 + k,
                email: &email,
                raw: None,
            },
            &RebindPolicy::Always,
            Some(&hints),
        )
        .unwrap();
    };
    // One first, so a sample does not pay for creating the blob directories.
    copy(0);
    let steps = steps_of(store.conn(), || (1..=SAMPLES).for_each(copy));
    let moved: i64 = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE mailbox = 'archive' AND thread_id = '<parent@x>'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        moved,
        (SAMPLES + 1) * copies,
        "every copy follows its new row"
    );
    steps / SAMPLES as u64
}

/// The cost of ingesting a copy of a stored Message-ID, which counts and
/// moves the other copies, grows with the copies and not with the mailbox
/// or the account. Both statements walked the account through
/// `messages_in_reply_to (account, …)`.
#[test]
fn a_new_copy_costs_the_same_in_a_large_mailbox_as_in_a_small_one() {
    let small = steps_per_new_copy(1_000, 30);
    let large = steps_per_new_copy(20_000, 30);
    eprintln!("VM steps per new copy of 30: 1000 -> {small}, 20000 -> {large}");
    assert!(
        large * 2 <= small * 3,
        "a new copy costs {large} steps at 20000 rows against {small} at 1000"
    );
}

/// Every statement one ingest runs, over the shapes the per-message path
/// takes: a new row threaded by its headers, by its server conversation and
/// by neither, a rebind onto a parked copy, a squatter unbound, a re-ingest
/// that releases blobs, and the failure counter the sync clears after each.
fn ingest_path_statements(store: &Store, blobs: &BlobStore) -> Vec<String> {
    fill(store, "Bulk", 50);
    fill(store, "inbox", 50);
    let parent = email("parent", "<parent@x>");
    ingest(store, blobs, "inbox", 1_000, &parent);
    let mut in_conversation = email("first of a conversation", "<conv-first@x>");
    in_conversation.attachments.push(AttachmentData {
        filename: "a.pdf".into(),
        content: b"%PDF".to_vec(),
        content_id: None,
    });
    let hints = ThreadHints {
        in_reply_to: None,
        references: None,
        conversation_id: Some("conv-1".into()),
    };
    ingest_message_threaded(
        store,
        blobs,
        &IngestInput {
            account: "acct",
            mailbox: "inbox",
            uid: 1_001,
            email: &in_conversation,
            raw: None,
        },
        &RebindPolicy::Always,
        Some(&hints),
    )
    .unwrap();
    // A copy parked on the move sentinel, for the rebind below to find.
    store
        .conn()
        .execute(
            "UPDATE messages SET uid = -id WHERE account = 'acct' AND mailbox = 'Bulk' AND uid = 7",
            [],
        )
        .unwrap();

    statements_of(store.conn(), || {
        let reply = email("reply", "<reply@x>");
        let raw = b"Message-ID: <reply@x>\r\nIn-Reply-To: <unseen@x>\r\n\
                    References: <parent@x> <unseen@x>\r\n\r\nbody\r\n";
        let input = IngestInput {
            account: "acct",
            mailbox: "Bulk",
            uid: 2_000,
            email: &reply,
            raw: Some(raw),
        };
        ingest_message(store, blobs, &input).unwrap();
        // A second copy in another folder: its earlier copy follows it.
        ingest_message(
            store,
            blobs,
            &IngestInput {
                mailbox: "inbox",
                uid: 2_001,
                ..input
            },
        )
        .unwrap();
        // The same UID again, with another body: the update path.
        let mut changed = email("reply", "<reply@x>");
        changed.body_text = "edited".into();
        ingest_message(
            store,
            blobs,
            &IngestInput {
                email: &changed,
                ..input
            },
        )
        .unwrap();
        // Threaded by the conversation alone.
        let later = email("later in the conversation", "<conv-later@x>");
        ingest_message_threaded(
            store,
            blobs,
            &IngestInput {
                account: "acct",
                mailbox: "inbox",
                uid: 1_002,
                email: &later,
                raw: None,
            },
            &RebindPolicy::Always,
            Some(&hints),
        )
        .unwrap();
        // The parked copy of Bulk 7 comes back on a new UID.
        let parked = email("parked", "<fill-Bulk-7@x>");
        ingest(store, blobs, "Bulk", 3_000, &parked);
        // A UID that holds another message: its row is unbound.
        ingest(store, blobs, "Bulk", 8, &email("squatted", "<other@x>"));
        clear_ingest_failure(store, "acct", "Bulk", 2_000);
    })
}

/// No statement on the per-message ingest path is planned as a walk of a
/// whole mailbox or account. The plans are taken on a store file made by
/// [`Store::open`], so the schema and its indexes are the ones a user's
/// store has, and with no statistics, as a user's store has none.
#[test]
fn no_statement_on_the_ingest_path_walks_a_mailbox() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
    let blobs = BlobStore::new(dir.path().join("blobs"));
    let statements = ingest_path_statements(&store, &blobs);
    assert!(
        statements.iter().any(|sql| sql == REBINDABLE_ROW_SQL),
        "the trace saw the rebind lookup: {statements:#?}"
    );

    let mut audited = std::collections::BTreeSet::new();
    let mut walks = Vec::new();
    for sql in &statements {
        let head = sql.trim_start().to_ascii_uppercase();
        let skipped = [
            "--",
            "BEGIN",
            "COMMIT",
            "ROLLBACK",
            "SAVEPOINT",
            "RELEASE",
            "PRAGMA",
        ];
        if skipped.iter().any(|s| head.starts_with(s)) || !audited.insert(sql.clone()) {
            continue;
        }
        for detail in plan_of(store.conn(), sql) {
            if let Some(why) = walks_a_mailbox(&detail) {
                walks.push(format!("{why}: {detail}\n  in {sql}"));
            }
        }
    }
    assert!(audited.len() >= 15, "audited {} statements", audited.len());
    assert!(walks.is_empty(), "{}", walks.join("\n"));
}

/// The audit's own rule tells a walk from a lookup.
#[test]
fn the_plan_audit_tells_a_walk_from_a_lookup() {
    let walk = "SEARCH messages USING INDEX sqlite_autoindex_messages_1 (account=? AND mailbox=?)";
    assert!(walks_a_mailbox(walk).is_some());
    assert!(walks_a_mailbox("SEARCH messages USING INDEX messages_list (account=?)").is_some());
    assert!(walks_a_mailbox("SCAN messages").is_some());
    assert!(walks_a_mailbox("SCAN message_blobs").is_some());
    let lookup =
        "SEARCH messages USING INDEX sqlite_autoindex_messages_1 (account=? AND mailbox=? AND uid=?)";
    assert!(walks_a_mailbox(lookup).is_none());
    assert!(
        walks_a_mailbox("SEARCH messages USING INDEX messages_message_id (message_id=?)").is_none()
    );
    assert!(walks_a_mailbox("SEARCH messages USING INTEGER PRIMARY KEY (rowid=?)").is_none());
    assert!(walks_a_mailbox("SCAN messages_fts VIRTUAL TABLE INDEX 0:").is_none());
    assert!(walks_a_mailbox("USE TEMP B-TREE FOR ORDER BY").is_none());
}

/// The rebind lookup as `2f2c0e40` wrote it, planned as a mailbox walk.
const WALKING_REBINDABLE_ROW_SQL: &str = "SELECT id, thread_id, uid
             FROM messages
             WHERE account = ?1 AND mailbox = ?2 AND message_id = ?3
             ORDER BY (uid >= 0), id";

/// A deterministic generator, so a failing seed can be replayed.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

type Candidate = (i64, Option<String>, i64);

fn candidates(
    conn: &Connection,
    sql: &str,
    account: &str,
    mailbox: &str,
    mid: &str,
) -> Vec<Candidate> {
    let mut stmt = conn.prepare(sql).unwrap();
    stmt.query_map((account, mailbox, mid), |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

/// The rebind lookup answers the rows it answered before it stopped walking
/// the mailbox, in the same order, on stores that hold every shape the
/// selection and the `(uid >= 0), id` preference care about: one Message-ID
/// in several mailboxes and accounts, several copies in one mailbox, UIDs on
/// both sides of zero and zero itself, ids that do not follow the UIDs, the
/// empty Message-ID, and lookups that match nothing.
#[test]
fn the_rebind_lookup_answers_what_the_walking_one_answered() {
    let accounts = ["a", "b"];
    let mailboxes = ["inbox", "Bulk", "sent"];
    let mids: Vec<String> = std::iter::once(String::new())
        .chain((0..8).map(|i| format!("<m{i}@x>")))
        .collect();
    let mut several_copies_mixed_signs = 0;
    for seed in 1..=6u64 {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let conn = store.conn();
        let mut rng = Lcg(seed);
        for _ in 0..800 {
            let id = 1 + rng.below(100_000) as i64;
            let uid = rng.below(401) as i64 - 200;
            let thread = (rng.below(4) != 0).then(|| format!("<t{}@x>", rng.below(5)));
            conn.execute(
                "INSERT OR IGNORE INTO messages (id, account, mailbox, uid, message_id, thread_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    id,
                    accounts[rng.below(2) as usize],
                    mailboxes[rng.below(3) as usize],
                    uid,
                    mids[rng.below(mids.len() as u64) as usize],
                    thread,
                ],
            )
            .unwrap();
        }
        for account in accounts.iter().chain(&["missing"]) {
            for mailbox in mailboxes.iter().chain(&["missing"]) {
                for mid in mids.iter().map(String::as_str).chain(["<absent@x>"]) {
                    let before =
                        candidates(conn, WALKING_REBINDABLE_ROW_SQL, account, mailbox, mid);
                    let after = candidates(conn, REBINDABLE_ROW_SQL, account, mailbox, mid);
                    assert_eq!(after, before, "seed {seed}: {account}/{mailbox} {mid:?}");
                    if before.len() >= 3
                        && before.iter().any(|c| c.2 < 0)
                        && before.iter().any(|c| c.2 >= 0)
                    {
                        several_copies_mixed_signs += 1;
                    }
                }
            }
        }
    }
    assert!(
        several_copies_mixed_signs > 20,
        "the stores hold copies on both sides of zero: {several_copies_mixed_signs}"
    );
}

/// The copies count of `gather_into_thread` as `2f2c0e40` wrote it, planned
/// as an account walk.
const WALKING_COPIES_SQL: &str = "SELECT COUNT(*), COALESCE(MAX(
                 in_reply_to IS NOT NULL AND ?4 IS NOT NULL AND in_reply_to <> ?4
             ), 0)
             FROM messages WHERE account = ?1 AND message_id = ?2 AND id <> ?3";

/// The copies move of `gather_into_thread` as `2f2c0e40` wrote it, planned
/// as an account walk.
const WALKING_MOVE_COPIES_SQL: &str = "UPDATE messages SET thread_id = ?5
             WHERE account = ?1 AND message_id = ?2 AND id <> ?3
               AND thread_id IS NOT ?5
               AND (in_reply_to IS NULL OR ?4 IS NULL OR in_reply_to = ?4)";

/// The thread the copies move into; no generated row is in it.
const GATHERED: &str = "<gathered@x>";

/// What a copies count and a copies move do for one new row: the count's
/// answer, the rows the move reports changed and the ids it moved into
/// [`GATHERED`]. The move is rolled back, so every case starts from the
/// same store.
type CopiesOutcome = ((i64, bool), usize, Vec<i64>);

fn copies_outcome(
    conn: &Connection,
    count_sql: &str,
    move_sql: &str,
    (account, mid, row_id, in_reply_to): (&str, &str, i64, Option<&str>),
) -> CopiesOutcome {
    let counted = conn
        .query_row(
            count_sql,
            rusqlite::params![account, mid, row_id, in_reply_to],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    conn.execute_batch("SAVEPOINT probe").unwrap();
    let changed = conn
        .execute(
            move_sql,
            rusqlite::params![account, mid, row_id, in_reply_to, GATHERED],
        )
        .unwrap();
    let moved = conn
        .prepare("SELECT id FROM messages WHERE thread_id = ?1 ORDER BY id")
        .unwrap()
        .query_map([GATHERED], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    conn.execute_batch("ROLLBACK TO probe; RELEASE probe")
        .unwrap();
    (counted, changed, moved)
}

/// A store of 600 rows over two accounts, three mailboxes and seven
/// Message-IDs (the empty one among them), each row answering no parent or
/// one of two, in no thread or one of four.
fn copies_store(seed: u64) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
    let mut rng = Lcg(seed);
    for _ in 0..600 {
        let parent = ["", "<p0@x>", "<p1@x>"][rng.below(3) as usize];
        let thread = (rng.below(4) != 0).then(|| format!("<t{}@x>", rng.below(4)));
        store
            .conn()
            .execute(
                "INSERT OR IGNORE INTO messages
                     (id, account, mailbox, uid, message_id, in_reply_to, thread_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULLIF(?6, ''), ?7)",
                rusqlite::params![
                    1 + rng.below(100_000) as i64,
                    ["a", "b"][rng.below(2) as usize],
                    ["inbox", "Bulk", "sent"][rng.below(3) as usize],
                    rng.below(401) as i64 - 200,
                    COPY_MIDS[rng.below(COPY_MIDS.len() as u64) as usize],
                    parent,
                    thread,
                ],
            )
            .unwrap();
    }
    (dir, store)
}

const COPY_MIDS: [&str; 7] = [
    "", "<m0@x>", "<m1@x>", "<m2@x>", "<m3@x>", "<m4@x>", "<m5@x>",
];

/// Where `count_sql` and `move_sql` part from the walking statements on the
/// store of `seed`, and how many cases had copies in both accounts and in
/// several mailboxes of one, with at least one row moved.
fn copies_disagreement(seed: u64, count_sql: &str, move_sql: &str) -> Result<usize, String> {
    let (_dir, store) = copies_store(seed);
    let conn = store.conn();
    let mut rng = Lcg(seed ^ 0xC0FFEE);
    let mut spread = 0;
    for account in ["a", "b", "missing"] {
        for mid in COPY_MIDS.iter().copied().chain(["<absent@x>"]) {
            let ids: Vec<i64> = conn
                .prepare("SELECT id FROM messages WHERE message_id = ?1 ORDER BY id")
                .unwrap()
                .query_map([mid], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            // No row of the store, and two of the rows carrying the
            // Message-ID, whichever account they are in.
            let mut row_ids = vec![0];
            for _ in 0..2 {
                if !ids.is_empty() {
                    row_ids.push(ids[rng.below(ids.len() as u64) as usize]);
                }
            }
            let (accounts, mailboxes): (i64, i64) = conn
                .query_row(
                    "SELECT COUNT(DISTINCT account),
                            (SELECT COUNT(DISTINCT mailbox) FROM messages
                             WHERE account = ?2 AND message_id = ?1)
                     FROM messages WHERE message_id = ?1",
                    [mid, account],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            for row_id in row_ids {
                for in_reply_to in [None, Some("<p0@x>"), Some("<p1@x>")] {
                    let case = (account, mid, row_id, in_reply_to);
                    let before =
                        copies_outcome(conn, WALKING_COPIES_SQL, WALKING_MOVE_COPIES_SQL, case);
                    let after = copies_outcome(conn, count_sql, move_sql, case);
                    if after != before {
                        return Err(format!(
                            "seed {seed}, {case:?}: {after:?} against the walking {before:?}"
                        ));
                    }
                    if accounts == 2 && mailboxes >= 2 && before.1 > 0 {
                        spread += 1;
                    }
                }
            }
        }
    }
    Ok(spread)
}

/// The copies count and the copies move answer and change what they did
/// before they stopped walking the account, on stores where one Message-ID
/// sits in several mailboxes of both accounts, answers different parents,
/// is empty, or is absent.
#[test]
fn the_copies_count_and_move_answer_what_the_walking_ones_answered() {
    let mut spread = 0;
    for seed in 1..=6u64 {
        spread += copies_disagreement(seed, COPIES_SQL, MOVE_COPIES_SQL)
            .unwrap_or_else(|why| panic!("{why}"));
    }
    assert!(
        spread > 50,
        "cases with copies across accounts and mailboxes: {spread}"
    );
}

/// The differential above has teeth: a count or a move that forgets the
/// account is caught.
#[test]
fn the_copies_differential_catches_a_statement_that_forgets_the_account() {
    let count_any_account = COPIES_SQL.replace("+account = ?1 AND ", "");
    let move_any_account = MOVE_COPIES_SQL.replace("+account = ?1 AND ", "");
    assert_ne!(count_any_account, COPIES_SQL);
    assert_ne!(move_any_account, MOVE_COPIES_SQL);
    for (count_sql, move_sql) in [
        (count_any_account.as_str(), MOVE_COPIES_SQL),
        (COPIES_SQL, move_any_account.as_str()),
    ] {
        let why = copies_disagreement(1, count_sql, move_sql)
            .expect_err("a statement that forgets the account is caught");
        eprintln!("caught: {why}");
    }
}

/// The threading headers are read from the message's header block alone,
/// whatever its body holds: they no longer depend on a parse of the whole
/// MIME tree, which a part whose headers do not parse fails.
#[test]
fn threading_headers_are_read_past_a_malformed_part() {
    let raw = b"Message-ID: <child@x>\r\nIn-Reply-To: <parent@x>\r\n\
                References: <root@x> <parent@x>\r\n\
                Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
                --b\r\n a part header that starts with a space\r\n\r\nbody\r\n--b--\r\n";
    assert!(mailparse::parse_mail(raw).is_err(), "the part is malformed");
    assert_eq!(
        threading_headers(raw),
        (
            Some("<parent@x>".to_string()),
            Some("<root@x> <parent@x>".to_string())
        )
    );
}
