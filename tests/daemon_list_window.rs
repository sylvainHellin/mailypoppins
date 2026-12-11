//! `message.list_window` over a real socket (D3a).
//!
//! A window is a run of one mailbox's rows around a place, with the mailbox's
//! total and the run's position, read without reading the rest of the mailbox.
//! These rows pin, against a daemon process started the way every slice starts
//! one:
//!
//! - walking the `after` cursors from the top lists exactly `message.list`'s
//!   rows in its order, and walking the `before` cursors from the bottom lists
//!   them reversed, on a mailbox with tied dates, a leap second whose date text
//!   and stamp disagree, an unparsable date, a date before 1970 and a row
//!   stored without a stamp;
//! - each row is the `message.list` row's fields, its `key` completing the
//!   answer's `selector_prefix` into the listing's selector;
//! - `position` is the count of rows above the window's first row;
//! - every anchor form, at the top, at the bottom, on a missing row and on an
//!   empty mailbox, and an anchored row keeps its place after an insert above
//!   it;
//! - `before + after` is cut to 1,000 rows, and hostile parameters and foreign
//!   or malformed cursors are refused with `-32602`, never a panic;
//! - the handshake lists the method.

mod support;

use std::path::Path;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::listing::{
    ListRow, MessageFlags, MessageListRow, MessageListWindow, MessageListing,
    METHOD_MESSAGE_LIST_WINDOW, ORD_UNDATED,
};

use mailypoppins::ingest::{ingest_message, IngestInput};
use mailypoppins::store::{BlobStore, Store};

use support::parity::{socket_path, DaemonFixture};
use support::read_fixture as fixture;

const DEADLINE: Duration = Duration::from_secs(30);

/// The rows [`seed_bulk`] adds to `alpha`'s inbox, three to a date.
const BULK_ROWS: usize = 1200;

/// `2024-01-01T00:00:00Z`, the first bulk row's date.
const BULK_EPOCH: i64 = 1_704_067_200;

/// `-32602`.
const INVALID_PARAMS: i32 = -32602;

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

struct Slice {
    /// Held for its `Drop`, which stops the daemon before the directory goes.
    #[allow(dead_code)]
    daemon: DaemonFixture,
    tmp: TempDir,
}

impl Slice {
    /// The read fixture plus the bulk and the odd rows in `alpha`'s inbox.
    fn start() -> Slice {
        let tmp = TempDir::new().expect("a temporary window root");
        fixture::seed(tmp.path());
        seed_bulk(tmp.path());
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// An initialized connection whose handshake requires the method.
    async fn connect(&self) -> Connection {
        let mut conn = within(
            "Connection::connect",
            Connection::connect(&socket_path(self.root())),
        )
        .await
        .expect("connecting to a live daemon socket succeeds");
        within(
            "Connection::initialize",
            conn.initialize(
                ClientInfo {
                    kind: ClientKind::Tui,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: self.root().to_path_buf(),
                    config_dir: self.root().to_path_buf(),
                },
                &[METHOD_MESSAGE_LIST_WINDOW],
                &[],
            ),
        )
        .await
        .expect("a handshake requiring message.list_window succeeds");
        conn
    }
}

/// [`BULK_ROWS`] rows three to a date an hour apart, then the odd ones: a
/// leap second ingested before the second it folds onto, an unparsable date,
/// a date before 1970, and a row whose stamp is cleared to `NULL` the way a
/// store written before `date_sort` holds one.
fn seed_bulk(root: &Path) {
    let dir = fixture::account_dir(root, fixture::ACCOUNT);
    let store = Store::open(dir.join("store.sqlite3")).expect("open the fixture store");
    let blobs = BlobStore::new(dir.join("blobs"));
    let mut uid = 100;
    let mut add = |date: String, id: String| {
        let mut email = fixture::email(
            &format!("Sender <{id}>"),
            "Sylvain Hellin <sylvain@example.com>",
            &format!("Bericht {id}"),
            &date,
            "",
        );
        email.message_id = Some(format!("<{id}>"));
        ingest_message(
            &store,
            &blobs,
            &IngestInput {
                account: fixture::ACCOUNT,
                mailbox: "inbox",
                uid,
                email: &email,
                raw: None,
            },
        )
        .expect("ingest a bulk row");
        uid += 1;
    };
    for n in 0..BULK_ROWS {
        let at = BULK_EPOCH + (n / 3) as i64 * 3600;
        let date = chrono::DateTime::from_timestamp(at, 0)
            .expect("a bulk date")
            .to_rfc2822();
        add(date, format!("bulk-{n}@example.com"));
    }
    add(
        "Tue, 30 Jun 2015 23:59:60 +0000".into(),
        "leap@example.com".into(),
    );
    add(
        "Tue, 30 Jun 2015 23:59:59 +0000".into(),
        "before-leap@example.com".into(),
    );
    add("not a date at all".into(), "unparsable@example.com".into());
    add(
        "Wed, 31 Dec 1969 12:00:00 +0000".into(),
        "sixties@example.com".into(),
    );
    add(
        "Thu, 1 Jan 2015 00:00:00 +0000".into(),
        "unstamped@example.com".into(),
    );
    drop(store);
    let conn = rusqlite::Connection::open(dir.join("store.sqlite3")).expect("open the store");
    let cleared = conn
        .execute(
            "UPDATE messages SET date_sort = NULL WHERE message_id = '<unstamped@example.com>'",
            [],
        )
        .expect("clear one stamp");
    assert_eq!(cleared, 1, "the unstamped row is in the store");
}

async fn within<F, T>(what: &str, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    match tokio::time::timeout(DEADLINE, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not answer within {DEADLINE:?}"),
    }
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    within(method, conn.call(method, params.clone()))
        .await
        .unwrap_or_else(|e| panic!("{method} {params} failed: {e:?}"))
}

/// The refusal a call answered, or a panic naming what came instead.
async fn refused(conn: &mut Connection, params: Value) -> mp_protocol::RpcError {
    match within(
        "refused",
        conn.call(METHOD_MESSAGE_LIST_WINDOW, params.clone()),
    )
    .await
    {
        Err(ClientError::Rpc(error)) => error,
        other => panic!("{params} was not refused: {other:?}"),
    }
}

/// The window `params` add to `alpha`'s inbox, with every key of the answer
/// checked against the documented ones.
async fn window(conn: &mut Connection, params: Value) -> MessageListWindow {
    window_of(conn, "inbox", params).await
}

async fn window_of(conn: &mut Connection, mailbox: &str, mut params: Value) -> MessageListWindow {
    let object = params.as_object_mut().expect("params are an object");
    object
        .entry("account")
        .or_insert_with(|| json!(fixture::ACCOUNT));
    object.entry("mailbox").or_insert_with(|| json!(mailbox));
    let answer = call(conn, METHOD_MESSAGE_LIST_WINDOW, params).await;
    let mut keys: Vec<&str> = answer
        .as_object()
        .expect("the answer is an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "account",
            "after_cursor",
            "anchor_index",
            "as_of",
            "at_end",
            "at_start",
            "before_cursor",
            "mailbox",
            "position",
            "rows",
            "selector_prefix",
            "total",
        ]
    );
    for row in answer["rows"].as_array().expect("rows are an array") {
        assert_lean(row);
    }
    let window: MessageListWindow =
        serde_json::from_value(answer.clone()).expect("the answer decodes");
    assert_eq!(
        serde_json::to_value(&window).unwrap(),
        answer,
        "the answer carries nothing its type drops"
    );
    window
}

/// The whole `message.list` of `alpha`'s `mailbox`.
async fn listing(conn: &mut Connection, mailbox: &str) -> MessageListing {
    let answer = call(
        conn,
        "message.list",
        json!({"account": fixture::ACCOUNT, "mailbox": mailbox}),
    )
    .await;
    serde_json::from_value(answer).expect("the listing decodes")
}

/// A row as the wire carries it: no `date_sort`, whose instant is `ord[0]`,
/// and no member that is `false`.
fn assert_lean(row: &Value) {
    let members = row.as_object().expect("a row is an object");
    assert!(!members.contains_key("date_sort"), "{row}");
    for flag in members["flags"]
        .as_object()
        .expect("flags are an object")
        .values()
    {
        assert_eq!(flag, &json!(true), "an unset flag is left out: {row}");
    }
    for member in ["has_attachments", "is_invite"] {
        assert_ne!(members.get(member), Some(&json!(false)), "{row}");
    }
    assert!(
        members.get("to").is_some_and(Value::is_string),
        "`to` is always sent: {row}"
    );
}

/// `ord[0]` spelled as `message.list` spells `date_sort`.
fn utc_spelling(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .expect("a stamp in chrono's range")
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string()
}

/// A window row is the listing row's fields, and its key completes the
/// prefix into the listing row's selector.
fn assert_same_row(prefix: &str, lean: &ListRow, full: &MessageListRow) {
    assert_eq!(format!("{prefix}{}", lean.key), full.selector);
    assert_eq!(lean.id, full.id);
    assert_eq!(lean.date_display, full.date_display);
    // `ord[0]` is the instant `date_sort` spells, except where the listing
    // reads its text from the header rather than the stamp: a header the
    // daemon could not parse (stamp 0, no date), a leap second (the stamp
    // folds it onto the second before) and a row stored without a stamp.
    match lean.ord[0] {
        0 => assert_eq!(full.date_sort, "", "{}", full.selector),
        ORD_UNDATED => {}
        _ if full.date_display.contains(":60") => {}
        secs => assert_eq!(utc_spelling(secs), full.date_sort, "{}", full.selector),
    }
    assert_eq!(MessageFlags::from(lean.flags), full.flags);
    assert_eq!(lean.from, full.from);
    assert_eq!(lean.to, full.to);
    assert_eq!(lean.subject, full.subject);
    assert_eq!(lean.has_attachments, full.has_attachments);
    assert_eq!(lean.is_invite, full.is_invite);
    assert_eq!(lean.note, full.note);
    assert_eq!(lean.ord[1], lean.id);
}

fn ids(rows: &[ListRow]) -> Vec<i64> {
    rows.iter().map(|row| row.id).collect()
}

/// A cursor spelled the way the daemon spells one, for the gap `(date, id)`.
fn cursor(date: i64, id: i64, account: &str, mailbox: &str) -> String {
    URL_SAFE_NO_PAD.encode(format!("w1\0{date}\0{id}\0{account}\0{mailbox}"))
}

// ---------------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------------

/// Paging down by `after` cursors from the top, and up by `before` cursors
/// from the bottom, lists exactly the whole listing, row for row.
#[test]
fn list_window_cursor_walks_list_the_whole_listing_in_order() {
    let slice = Slice::start();
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let mut conn = slice.connect().await;
        let full = listing(&mut conn, "inbox").await;
        let total = full.messages.len();
        assert_eq!(
            total,
            BULK_ROWS + 5 + 4,
            "the bulk, the odd and the fixture rows"
        );
        assert_eq!(full.total as usize, total);

        // The odd rows are where the design said the date text and the
        // integer order disagree: the leap second is listed below the second
        // it folds onto although its text is the greater.
        let place = |id: &str| {
            full.messages
                .iter()
                .position(|row| row.selector.ends_with(id))
                .unwrap_or_else(|| panic!("{id} is listed"))
        };
        let leap = place("/leap@example.com");
        let before_leap = place("/before-leap@example.com");
        assert!(before_leap < leap, "the tie is broken by id, newer first");
        assert!(full.messages[leap].date_sort > full.messages[before_leap].date_sort);
        assert_eq!(
            place("/unstamped@example.com"),
            total - 1,
            "NULL sorts last"
        );

        let mut walked: Vec<ListRow> = Vec::new();
        let mut page = window(
            &mut conn,
            json!({"anchor": {"edge": "start"}, "after": 200}),
        )
        .await;
        assert!(page.at_start);
        assert_eq!(page.selector_prefix, "mp://alpha/inbox/");
        // A walk that stops advancing fails at the bound rather than hanging.
        let bound = total / 200 + 2;
        for pages in 1.. {
            assert!(pages <= bound, "the walk never reached the end");
            assert_eq!(page.total as usize, total);
            assert_eq!(
                page.position as usize,
                walked.len(),
                "position counts the rows above"
            );
            assert_eq!(page.anchor_index, 0);
            walked.extend(page.rows.iter().cloned());
            if page.at_end {
                break;
            }
            assert_eq!(page.rows.len(), 200);
            let next = page.after_cursor.clone();
            page = window(&mut conn, json!({"anchor": {"after": next}, "after": 200})).await;
        }
        assert_eq!(walked.len(), total);
        for (lean, row) in walked.iter().zip(&full.messages) {
            assert_same_row(&page.selector_prefix, lean, row);
        }
        assert!(
            walked.windows(2).all(|pair| pair[0].ord > pair[1].ord),
            "ord falls strictly down the list"
        );

        let mut climbed: Vec<Vec<ListRow>> = Vec::new();
        let mut page = window(&mut conn, json!({"anchor": {"edge": "end"}, "before": 200})).await;
        assert!(page.at_end);
        for pages in 1.. {
            assert!(pages <= bound, "the climb never reached the start");
            assert_eq!(
                page.anchor_index as usize,
                page.rows.len(),
                "every row is above the gap"
            );
            let seen: usize = climbed.iter().map(Vec::len).sum();
            assert_eq!(page.position as usize + page.rows.len() + seen, total);
            climbed.push(page.rows.clone());
            if page.at_start {
                break;
            }
            let next = page.before_cursor.clone();
            page = window(
                &mut conn,
                json!({"anchor": {"before": next}, "before": 200}),
            )
            .await;
        }
        let climbed: Vec<ListRow> = climbed.into_iter().rev().flatten().collect();
        assert_eq!(
            ids(&climbed),
            ids(&walked),
            "the climb lists the walk reversed"
        );
    });
}

/// Every anchor form, at the top, at the bottom, in the middle, on a missing
/// row and on an empty mailbox; the window's position is always the count of
/// rows above its first row.
#[test]
fn list_window_anchors_place_the_window_where_they_name() {
    let slice = Slice::start();
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let mut conn = slice.connect().await;
        let full = listing(&mut conn, "inbox").await;
        let all: Vec<i64> = full.messages.iter().map(|row| row.id).collect();
        let total = all.len();
        let slice_of = |from: usize, to: usize| all[from..to.min(total)].to_vec();

        // The id of a row: in the middle, the top and the bottom.
        for at in [600, 0, total - 1] {
            let page = window(
                &mut conn,
                json!({"anchor": {"id": all[at]}, "before": 3, "after": 3}),
            )
            .await;
            let from = at.saturating_sub(3);
            assert_eq!(ids(&page.rows), slice_of(from, at + 3), "id anchor at {at}");
            assert_eq!(page.position as usize, from);
            assert_eq!(page.anchor_index as usize, at - from);
            assert_eq!(page.at_start, from == 0);
            assert_eq!(page.at_end, at + 3 >= total);
        }

        // A missing id reads from the top, or from the place its ord names.
        let page = window(&mut conn, json!({"anchor": {"id": i64::MAX}, "after": 2})).await;
        assert_eq!(ids(&page.rows), slice_of(0, 2));
        let middle = window(&mut conn, json!({"anchor": {"id": all[600]}, "after": 1})).await;
        let ord = middle.rows[0].ord;
        let page = window(
            &mut conn,
            json!({"anchor": {"id": i64::MAX - 1, "ord": ord}, "before": 1, "after": 2}),
        )
        .await;
        assert_eq!(
            ids(&page.rows),
            slice_of(599, 602),
            "the ord of a row that left"
        );
        assert_eq!(page.position, 599);
        // A row of another mailbox is not this mailbox's row.
        let sent = listing(&mut conn, "sent").await;
        let page = window(
            &mut conn,
            json!({"anchor": {"id": sent.messages[0].id}, "after": 1}),
        )
        .await;
        assert_eq!(ids(&page.rows), slice_of(0, 1));

        // The edges.
        let page = window(
            &mut conn,
            json!({"anchor": {"edge": "start"}, "before": 5, "after": 2}),
        )
        .await;
        assert_eq!(ids(&page.rows), slice_of(0, 2));
        assert_eq!((page.position, page.anchor_index), (0, 0));
        let page = window(
            &mut conn,
            json!({"anchor": {"edge": "end"}, "before": 2, "after": 5}),
        )
        .await;
        assert_eq!(ids(&page.rows), slice_of(total - 2, total));
        assert_eq!(page.position as usize, total - 2);
        assert!(page.at_end && !page.at_start);

        // Positions, past the end included.
        for at in [0usize, 1, 700, total - 1] {
            let page = window(
                &mut conn,
                json!({"anchor": {"position": at}, "before": 2, "after": 2}),
            )
            .await;
            let from = at.saturating_sub(2);
            assert_eq!(ids(&page.rows), slice_of(from, at + 2), "position {at}");
            assert_eq!(page.position as usize, from);
        }
        for at in [total as u64, total as u64 + 1, u64::MAX] {
            let page = window(
                &mut conn,
                json!({"anchor": {"position": at}, "before": 2, "after": 2}),
            )
            .await;
            assert_eq!(ids(&page.rows), slice_of(total - 2, total), "position {at}");
            assert!(page.at_end);
        }

        // A date: the newest row dated on or before the end of that UTC day.
        let page = window(
            &mut conn,
            json!({"anchor": {"date": "2024-01-03"}, "after": 1}),
        )
        .await;
        let end_of_day = BULK_EPOCH + 3 * 86_400 - 1;
        let expected = full
            .messages
            .iter()
            .position(|row| {
                row.date_sort.as_str() <= "2024-01-03T23:59:59" && row.date_sort.starts_with("2024")
            })
            .expect("a row on or before the day");
        assert_eq!(ids(&page.rows), slice_of(expected, expected + 1));
        assert!(page.rows[0].ord[0] <= end_of_day);
        assert_eq!(page.position as usize, expected);
        // A day before every date anchors below the dated rows, above the
        // one stored without a stamp.
        let page = window(
            &mut conn,
            json!({"anchor": {"date": "1900-01-01"}, "before": 1, "after": 5}),
        )
        .await;
        assert_eq!(ids(&page.rows), slice_of(total - 2, total));
        assert_eq!(page.anchor_index, 1);
        assert!(page.at_end);
        let page = window(
            &mut conn,
            json!({"anchor": {"date": "2999-12-31"}, "after": 1}),
        )
        .await;
        assert_eq!(ids(&page.rows), slice_of(0, 1));

        // A cursor named by hand is a gap like any other.
        let page = window(
            &mut conn,
            json!({"anchor": {"after": cursor(i64::MAX, i64::MAX, "alpha", "inbox")}, "after": 1}),
        )
        .await;
        assert_eq!(ids(&page.rows), slice_of(0, 1));

        // An empty mailbox answers every anchor with no rows.
        let empty = listing(&mut conn, "archive").await;
        assert_eq!(empty.total, 0, "the archive holds nothing");
        for anchor in [
            json!({"edge": "start"}),
            json!({"edge": "end"}),
            json!({"id": all[0]}),
            json!({"position": 3}),
            json!({"date": "2024-01-01"}),
        ] {
            let page = window_of(
                &mut conn,
                "archive",
                json!({"anchor": anchor, "before": 5, "after": 5}),
            )
            .await;
            assert!(page.rows.is_empty(), "{anchor}");
            assert_eq!((page.total, page.position), (0, 0), "{anchor}");
            assert!(page.at_start && page.at_end, "{anchor}");
            assert_eq!(page.before_cursor, page.after_cursor, "{anchor}");
        }

        // `as_of` is the state revision, read before the rows.
        let revision = call(&mut conn, "state.bootstrap", json!({})).await["revision"]
            .as_u64()
            .expect("a revision");
        let page = window(&mut conn, json!({"anchor": {"edge": "start"}})).await;
        assert!(page.as_of >= revision && page.as_of > 0);
    });
}

/// A row anchored on keeps its place when a newer row arrives above it: the
/// rows around it are the same and only `position` moves.
#[test]
fn list_window_an_anchored_row_keeps_its_place_after_an_insert_above() {
    let slice = Slice::start();
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let mut conn = slice.connect().await;
        let full = listing(&mut conn, "inbox").await;
        let anchor = full.messages[300].id;
        let params = json!({"anchor": {"id": anchor}, "before": 4, "after": 4});
        let first = window(&mut conn, params.clone()).await;
        let below = window(
            &mut conn,
            json!({"anchor": {"after": first.after_cursor}, "after": 4}),
        )
        .await;

        let mut newest = fixture::email(
            "new@example.com",
            "sylvain@example.com",
            "Newer than everything",
            "Fri, 1 Jan 2027 00:00:00 +0000",
            "",
        );
        newest.message_id = Some("<newest@example.com>".into());
        fixture::ingest(slice.root(), fixture::ACCOUNT, "inbox", 9000, &newest);

        let again = window(&mut conn, params).await;
        assert_eq!(ids(&again.rows), ids(&first.rows));
        assert_eq!(again.anchor_index, first.anchor_index);
        assert_eq!(again.position, first.position + 1);
        assert_eq!(again.total, first.total + 1);
        let below_again = window(
            &mut conn,
            json!({"anchor": {"after": first.after_cursor}, "after": 4}),
        )
        .await;
        assert_eq!(
            ids(&below_again.rows),
            ids(&below.rows),
            "an old cursor still names its gap"
        );
        assert_eq!(below_again.position, below.position + 1);
    });
}

/// How `JSON.stringify` spells an integer a JavaScript client holds as a
/// double: the shortest digits that read back as the same double, without
/// an exponent below `1e21`. Rust's float `Display` spells it the same way.
fn javascript_spelling(n: i64) -> String {
    format!("{}", n as f64)
}

/// Every number in `value` is an integer a double holds exactly, so a
/// JavaScript client reads it unchanged.
fn assert_exact_in_a_double(value: &Value, path: &str) {
    const EXACT: u64 = 1 << 53;
    match value {
        Value::Number(n) => {
            let exact = n
                .as_i64()
                .map(i64::unsigned_abs)
                .or_else(|| n.as_u64())
                .is_some_and(|n| n <= EXACT);
            assert!(exact, "{path} is {n}, which a double does not hold");
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                assert_exact_in_a_double(item, &format!("{path}[{i}]"));
            }
        }
        Value::Object(members) => {
            for (key, member) in members {
                assert_exact_in_a_double(member, &format!("{path}.{key}"));
            }
        }
        _ => {}
    }
}

/// A JavaScript client holds every number as a double and sends it back as
/// `JSON.stringify` spells it: every number of an answer is one a double
/// holds exactly, and the `ord` of each bottom row (an unparsable date, a
/// date before 1970, a row stored without a stamp) and the cursors read back
/// to the same place.
#[test]
fn list_window_ord_and_cursors_survive_a_javascript_round_trip() {
    let slice = Slice::start();
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let mut conn = slice.connect().await;
        let top = window(&mut conn, json!({"anchor": {"edge": "start"}, "after": 3})).await;
        let bottom = window(&mut conn, json!({"anchor": {"edge": "end"}, "before": 3})).await;
        let total = bottom.total;
        assert_eq!(
            bottom.rows[2].ord[0], ORD_UNDATED,
            "the row stored without a stamp"
        );

        // No row holds this id, so the window opens where the ord says.
        let missing = javascript_spelling((1 << 53) - 1);
        for (i, row) in bottom.rows.iter().enumerate() {
            let raw = format!(
                r#"{{"account":"{}","mailbox":"inbox","anchor":{{"id":{missing},"ord":[{},{}]}},"before":1,"after":1}}"#,
                fixture::ACCOUNT,
                javascript_spelling(row.ord[0]),
                javascript_spelling(row.ord[1]),
            );
            let params: Value = serde_json::from_str(&raw).expect("the request parses");
            let page = window(&mut conn, params).await;
            let at = total - 3 + i as u64;
            assert_eq!(page.anchor_index, 1, "{raw}");
            assert_eq!(page.rows[1].id, row.id, "{raw}");
            assert_eq!(page.position, at - 1, "{raw}");
        }

        for page in [&top, &bottom] {
            for (side, cursor) in [("after", &page.after_cursor), ("before", &page.before_cursor)] {
                let spelled = serde_json::to_string(cursor).unwrap();
                let raw = format!(
                    r#"{{"account":"{}","mailbox":"inbox","anchor":{{"{side}":{spelled}}},"before":2,"after":2}}"#,
                    fixture::ACCOUNT,
                );
                let params: Value = serde_json::from_str(&raw).expect("the request parses");
                let read_back = window(&mut conn, params).await;
                let direct = window(
                    &mut conn,
                    json!({"anchor": {side: cursor}, "before": 2, "after": 2}),
                )
                .await;
                assert_eq!(ids(&read_back.rows), ids(&direct.rows), "{raw}");
                assert_eq!(read_back.position, direct.position, "{raw}");
            }
        }

        for page in [&top, &bottom] {
            assert_exact_in_a_double(&serde_json::to_value(page).unwrap(), "answer");
        }
    });
}

/// `before + after` is cut to 1,000 rows, and every hostile parameter is
/// refused with `-32602` rather than read without bound or panicking.
#[test]
fn list_window_clamps_and_refuses_hostile_params() {
    let slice = Slice::start();
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    runtime.block_on(async {
        let mut conn = slice.connect().await;
        let full = listing(&mut conn, "inbox").await;
        let all: Vec<i64> = full.messages.iter().map(|row| row.id).collect();

        let page = window(
            &mut conn,
            json!({"anchor": {"id": all[100]}, "before": 5000, "after": 5000}),
        )
        .await;
        assert_eq!(
            page.rows.len(),
            1000,
            "after takes the whole budget it can use"
        );
        assert_eq!(page.anchor_index, 0);
        let page = window(
            &mut conn,
            json!({"anchor": {"id": all[600]}, "before": 700, "after": 600}),
        )
        .await;
        assert_eq!(page.rows.len(), 1000);
        assert_eq!(page.anchor_index, 400, "before gets what after left");
        let page = window(
            &mut conn,
            json!({"anchor": {"edge": "start"}, "before": u64::MAX, "after": u64::MAX}),
        )
        .await;
        assert_eq!(page.rows.len(), 1000);
        let page = window(
            &mut conn,
            json!({"anchor": {"edge": "end"}, "before": u64::MAX}),
        )
        .await;
        assert_eq!(page.rows.len(), 1000);
        let page = window(
            &mut conn,
            json!({"anchor": {"edge": "end"}, "before": u64::MAX, "after": u64::MAX}),
        )
        .await;
        assert!(
            page.rows.is_empty(),
            "after takes the budget, and nothing is below the end"
        );
        let page = window(&mut conn, json!({"anchor": {"edge": "start"}})).await;
        assert!(page.rows.is_empty(), "before and after default to no rows");
        assert_eq!(page.total as usize, all.len());

        let other_mailbox = window_of(
            &mut conn,
            "sent",
            json!({"anchor": {"edge": "start"}, "after": 1}),
        )
        .await
        .before_cursor;
        let other_account = {
            let answer = call(
                &mut conn,
                METHOD_MESSAGE_LIST_WINDOW,
                json!({"account": fixture::OTHER_ACCOUNT, "mailbox": "inbox",
                       "anchor": {"edge": "start"}, "after": 1}),
            )
            .await;
            answer["before_cursor"]
                .as_str()
                .expect("a cursor")
                .to_string()
        };
        let good = window(&mut conn, json!({"anchor": {"edge": "start"}, "after": 1}))
            .await
            .after_cursor;

        let hostile = [
            json!({"anchor": {"edge": "start"}, "before": -1}),
            json!({"anchor": {"edge": "start"}, "after": 1.5}),
            json!({"anchor": {"edge": "start"}, "after": "3"}),
            json!({"anchor": {"edge": "start"}, "after": 1e20}),
            json!({"anchor": {"position": -1}}),
            json!({"anchor": {"position": 1e30}}),
            json!({"anchor": {"position": "4"}}),
            json!({"anchor": {"id": "x"}}),
            json!({"anchor": {"id": 3, "ord": [1]}}),
            json!({"anchor": {"id": 3, "ord": [1, 2, 3]}}),
            json!({"anchor": {"id": 3, "ord": ["a", 2]}}),
            json!({"anchor": {"ord": [1, 2]}}),
            json!({"anchor": {"edge": "middle"}}),
            json!({"anchor": {"edge": "start", "position": 3}}),
            json!({"anchor": {"date": "2024-13-45"}}),
            json!({"anchor": {"date": "yesterday"}}),
            json!({"anchor": {"date": "+275760-09-13"}}),
            json!({"anchor": {}}),
            json!({"anchor": "start"}),
            json!({"anchor": null}),
            json!({}),
            json!({"anchor": {"after": "!!!"}}),
            json!({"anchor": {"after": ""}}),
            json!({"anchor": {"after": URL_SAFE_NO_PAD.encode("w1\0x\0y\0alpha\0inbox")}}),
            json!({"anchor": {"after": URL_SAFE_NO_PAD.encode("w2\x001\x002\0alpha\0inbox")}}),
            json!({"anchor": {"after": URL_SAFE_NO_PAD.encode("w1\x001\x002\0alpha")}}),
            json!({"anchor": {"after": URL_SAFE_NO_PAD.encode([0xff, 0xfe, 0x00])}}),
            json!({"anchor": {"before": other_mailbox}}),
            json!({"anchor": {"after": other_account}}),
            json!({"anchor": {"after": format!("{good}{}", "A".repeat(10_000))}}),
            json!({"anchor": {"after": good, "before": good}}),
            json!({"anchor": {"edge": "start"}, "filter": "x"}),
            json!({"anchor": {"edge": "start"}, "filter": {"text": 3}}),
            json!({"anchor": {"edge": "start"}, "view": "conversations"}),
            json!({"anchor": {"edge": "start"}, "view": "threads"}),
            json!({"anchor": {"edge": "start"}, "limit": 3}),
        ];
        for params in hostile {
            let error = refused(&mut conn, {
                let mut params = params.clone();
                let object = params.as_object_mut().unwrap();
                object
                    .entry("account")
                    .or_insert_with(|| json!(fixture::ACCOUNT));
                object.entry("mailbox").or_insert_with(|| json!("inbox"));
                params
            })
            .await;
            assert_eq!(error.code, INVALID_PARAMS, "{params}: {}", error.message);
        }
        let error = refused(
            &mut conn,
            json!({"account": fixture::ACCOUNT, "mailbox": "inbox",
            "anchor": {"edge": "start"}, "filter": {"subject": "x"}}),
        )
        .await;
        assert!(error.message.contains("subject"), "{}", error.message);
        let error = refused(
            &mut conn,
            json!({"account": fixture::ACCOUNT, "mailbox": "inbox",
            "anchor": {"edge": "start"}, "view": "conversations"}),
        )
        .await;
        assert!(error.message.contains("conversations"), "{}", error.message);

        // An unknown mailbox or account is refused as message.list refuses it.
        let error = refused(
            &mut conn,
            json!({"account": fixture::ACCOUNT, "mailbox": "nowhere",
            "anchor": {"edge": "start"}}),
        )
        .await;
        assert_eq!(error.code, INVALID_PARAMS);
        let error = refused(
            &mut conn,
            json!({"account": fixture::UNKNOWN_ACCOUNT, "mailbox": "inbox",
            "anchor": {"edge": "start"}}),
        )
        .await;
        let listed = match within(
            "message.list",
            conn.call(
                "message.list",
                json!({"account": fixture::UNKNOWN_ACCOUNT, "mailbox": "inbox"}),
            ),
        )
        .await
        {
            Err(ClientError::Rpc(error)) => error,
            other => panic!("message.list of an unknown account answered {other:?}"),
        };
        assert_eq!(error.code, listed.code);

        // The connection is still served after all of it.
        let page = window(&mut conn, json!({"anchor": {"edge": "start"}, "after": 1})).await;
        assert_eq!(page.rows.len(), 1);
    });
}
