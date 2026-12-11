//! `LST-09` and `LST-08`: the two operations that put the TUI's server search
//! leg behind the daemon (#0126, plan unit P5-U10c).
//!
//! This is a **contract test**, written before either method exists and
//! against the shapes fixed here, in `docs/daemon-protocol.md` and in the four
//! `message.{fetch,search_server}.{request,response}.json` fixtures. It
//! compiles at HEAD and fails at HEAD with `-32601`. The implementer does not
//! edit this file.
//!
//! # The surface under test
//!
//! ```text
//! message.fetch         {account, mailbox, message_id}      -> {operation_id}
//!   settles with        {account, mailbox, uid, row_id, selector, already_present}
//!
//! message.search_server {account, query, mailboxes?, limit?, exclude_message_ids?,
//!                        from?, to?, cc?, subject?, body_query?, filename?,
//!                        has_attachment?, after?, before?}
//!                                                           -> {operation_id}
//!   streams             state.event kind `message.server_hit`
//!                       payload {operation_id, hit: ServerSearchHit}
//!   settles with        {account, query, hits, deduplicated, unreachable: [{mailbox, error}],
//!                        coverage: server|local, local_terms, local_mailboxes,
//!                        truncated, capped}
//! ```
//!
//! `coverage` and `local_terms` joined the settle in PERSO-131: on a plain IMAP
//! server `has:attachment` is answered from the local store, and the settle
//! names it as `mp mail search --json` does. PERSO-175 made `limit` the number of
//! hits the whole search answers with, added `truncated` and `capped`, the
//! field filters `mp mail search` takes as flags, and took any folder the server
//! lists as a mailbox, when `mp mail search` moved onto this method.
//!
//! # Why `message.search_server` and not `message.list_server`
//!
//! `docs/parity-matrix.md`'s `LST-08` note named the method `message.list_server`.
//! That name was taken when this was written: P4-U10 had registered it as the
//! query behind `mp fetch`, `{account, mailbox, limit, criteria?}` against one
//! mailbox. It was not the search leg, and redefining a live method would have
//! been a protocol break for a command that had nothing to do with this one.
//! `mp fetch` and its method were retired on 2026-10-22 as a duplicate of
//! `mp mail search --mailbox`, which runs on this method.
//!
//! `LST-06`'s own note in the same document already names the method this
//! wants: `message.search_server`, "the twin of `message.list_server`". That is
//! what this file pins, and the matrix's `LST-08` line is corrected to match.
//!
//! # Why an operation, and what streams
//!
//! `src/tui/helpers.rs`'s `lib_do_multi_search` opens one IMAP session,
//! searches each target mailbox in turn with a per-mailbox budget, and returns
//! when the last one answers. The TUI runs it on a background thread and
//! paints the whole batch at the end. Moving it onto an operation with
//! streamed hits is what lets the overlay fill in as the mailboxes answer,
//! which is what the local-first pass (#0105) already does for the FTS half.
//!
//! **One hit per event**, kind `message.server_hit`, payload
//! `{operation_id, hit}`. The operation id is on the payload because a client
//! may have two searches in flight after a fast retype, and the overlay's own
//! generation counter is exactly that problem solved client-side today.
//!
//! **The query travels as the grammar a user types.** The overlay holds a
//! parsed `search::Query`, and the method takes a string, so the client renders
//! it back with `search::to_query_string`. One parser serves every backend,
//! which is `LST-06`'s whole point, and an engine enum on the wire would pin
//! the AST into the protocol.
//!
//! **Deduplication is by Message-ID and it is the daemon's.** The local pass
//! has already run when the server leg starts, so the client sends the
//! Message-IDs it is already showing as `exclude_message_ids` and the daemon
//! drops a hit that matches one, counting it in `deduplicated`. Dropping them
//! client-side would work too and would make the count a client-side fact that
//! no other client could reproduce.
//!
//! **A mailbox that fails does not fail the operation.** `lib_do_multi_search`
//! logs a warning per mailbox and keeps going, because a search across five
//! folders that one server refuses is still four folders of answers; the
//! settle's `unreachable` is that list, and the operation `succeeded`.
//!
//! # `message.fetch` is idempotent, not a refusal
//!
//! The overlay's `f` refuses a hit it can already see with "Already in the
//! local store", and that refusal is a client-side guard over a row the hit had
//! already resolved to. The method does not repeat it: a fetch of a message the
//! store already holds answers with that row and `already_present: true`, and
//! opens no session. Two reasons. A client that raced a sync would otherwise
//! get an error for the state it wanted, and the short-circuit is what makes
//! the method's success path reachable in a test with no server, which is the
//! only part of it that is.
//!
//! The client keeps its sentence by branching on `already_present`, which is
//! one boolean against a refusal it would have had to match on.
//!
//! # The happy paths, and the manual check
//!
//! Neither method's happy path runs without a server: `message.fetch` has to
//! `UID SEARCH HEADER Message-ID` and fetch the bytes, and
//! `message.search_server` has to run a `SEARCH` per mailbox. The contract
//! rows use `tests/support/sync_fixture.rs`'s `gamma` account, which configures
//! a server on the discard port and has no credentials, so credential
//! resolution refuses *before* anything opens a socket. The `wire` module at the
//! end of this file runs both happy paths against the fake IMAP server of
//! `tests/support/fake_imap.rs` (PERSO-210): a server-only hit found and
//! fetched into the store once, which are steps 1, 3 and 4 of the check below
//! short of the TUI's own rendering.
//!
//! So what the contract rows pin is the shape: the methods are registered and declared
//! the way the operation family declares one, the parameters are validated, the
//! two account refusals are the read family's, the idempotent fetch settles
//! without a server, and an account that cannot be reached settles as a failed
//! operation carrying the secret store's own sentence rather than throwing at
//! the call.
//!
//! **The owner's manual check, once the implementer is done**, against a real
//! account (`~/notes` has the TUM and Proton setups):
//!
//! 1. `mp tui`, `ff`, type a term that is on the server and not in the local
//!    index, and confirm hits appear one at a time rather than in one batch.
//! 2. Confirm a term that is in *both* shows once, and that the footer's count
//!    of server hits excludes it.
//! 3. Put the cursor on a server-only hit, press `f`, and confirm the row
//!    becomes openable (`Enter` renders its Markdown) without a sync.
//! 4. Press `f` again on the same row and confirm the overlay says "Already in
//!    the local store" rather than fetching it twice.
//! 5. Disconnect the network and repeat 1: the overlay reports the failure per
//!    mailbox and the local pass's hits stay on screen.

mod support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::{ErrorCode, RpcError};

use mailypoppins::store::read;

use support::parity::{socket_path, DaemonFixture};
use support::sync_fixture as fixture;

const DEADLINE: Duration = Duration::from_secs(20);

/// An operation settles within this, or the row fails rather than hanging.
const SETTLE_DEADLINE: Duration = Duration::from_secs(30);

/// `LST-09`.
const FETCH: &str = "message.fetch";

/// `LST-08`, and since PERSO-175 `LST-06`, the server leg of `mp mail search`.
const SEARCH_SERVER: &str = "message.search_server";

/// The keys a settled `message.fetch` answers with.
const FETCH_RESULT: [&str; 6] = [
    "account",
    "already_present",
    "mailbox",
    "row_id",
    "selector",
    "uid",
];

/// The keys a settled `message.search_server` answers with.
const SEARCH_RESULT: [&str; 9] = [
    "account",
    "capped",
    "coverage",
    "deduplicated",
    "hits",
    "local_terms",
    "query",
    "truncated",
    "unreachable",
];

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

/// The sync fixture: the read fixture's accounts plus `gamma`, which
/// configures a server it has no credentials for.
struct Slice {
    /// Held for its `Drop`, which stops the daemon before the directory it was
    /// reading goes away.
    #[allow(dead_code)]
    daemon: DaemonFixture,
    tmp: TempDir,
}

impl Slice {
    fn start() -> Slice {
        let tmp = TempDir::new().expect("a temporary server-leg root");
        fixture::seed(tmp.path());
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    /// The same fixture with [`fixture::SERVER_ACCOUNT`]'s store taken back
    /// off disk, which is what an account that has a server configured and has
    /// never synced looks like.
    ///
    /// The removal happens before the daemon starts, so the daemon never saw
    /// the file: `fixture::seed` creates it for the engine-lock rows, and this
    /// slice's one filesystem assertion needs it gone.
    fn start_without_the_server_account_store() -> Slice {
        let tmp = TempDir::new().expect("a temporary server-leg root");
        fixture::seed(tmp.path());
        for path in server_account_store_files(tmp.path()) {
            if path.exists() {
                std::fs::remove_file(&path)
                    .unwrap_or_else(|e| panic!("remove {}: {e}", path.display()));
            }
        }
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    fn root(&self) -> &std::path::Path {
        self.tmp.path()
    }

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
                    kind: ClientKind::Cli,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: self.root().to_path_buf(),
                    config_dir: self.root().to_path_buf(),
                },
                &[],
                &[],
            ),
        )
        .await
        .expect("a compatible handshake succeeds");
        conn
    }
}

/// The three files a sqlite store of [`fixture::SERVER_ACCOUNT`] occupies.
fn server_account_store_files(root: &std::path::Path) -> [PathBuf; 3] {
    let dir = fixture::account_dir(root, fixture::SERVER_ACCOUNT);
    [
        dir.join("store.sqlite3"),
        dir.join("store.sqlite3-wal"),
        dir.join("store.sqlite3-shm"),
    ]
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
    within(method, conn.call(method, params))
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e:?}"))
}

async fn call_err(conn: &mut Connection, method: &str, params: Value) -> RpcError {
    let error = within(method, conn.call(method, params))
        .await
        .expect_err("this call must be refused");
    match error {
        ClientError::Rpc(error) => error,
        other => panic!("{method}: expected a typed RPC error, got {other:?}"),
    }
}

fn operation_id(result: &Value) -> String {
    let id = result["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("an operation answers with an operation_id: {result}"));
    assert!(!id.is_empty(), "an operation id is never empty");
    id.to_string()
}

/// Poll `operation.status` until the operation leaves `queued`/`running`.
async fn settle(conn: &mut Connection, id: &str) -> Value {
    let start = Instant::now();
    loop {
        let status = call(conn, "operation.status", json!({"operation_id": id})).await;
        let state = status["state"]
            .as_str()
            .unwrap_or_else(|| panic!("operation.status always carries a state: {status}"))
            .to_string();
        if matches!(state.as_str(), "succeeded" | "failed" | "cancelled") {
            return status;
        }
        assert!(
            start.elapsed() < SETTLE_DEADLINE,
            "operation {id} was still {state} after {SETTLE_DEADLINE:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn succeeded(status: &Value) -> &Value {
    assert_eq!(
        status["state"], "succeeded",
        "this operation must succeed, got {status}"
    );
    &status["result"]
}

fn assert_keys(value: &Value, expected: &[&str], label: &str) {
    let map = value
        .as_object()
        .unwrap_or_else(|| panic!("{label} is a JSON object, got {value}"));
    let mut found: Vec<&str> = map.keys().map(String::as_str).collect();
    found.sort_unstable();
    let mut want: Vec<&str> = expected.to_vec();
    want.sort_unstable();
    assert_eq!(
        found, want,
        "{label} carries exactly these fields, got {value}"
    );
}

// ---------------------------------------------------------------------------
// 1. Both methods are registered
// ---------------------------------------------------------------------------

/// The handshake derives the capability list from the dispatcher, so the two
/// names appearing there is what says they are registered.
///
/// It also pins that `message.list_server`, `mp fetch`'s query, is gone with
/// the command (2026-10-22): the search leg is the one server message query.
///
/// **Fails at HEAD**: neither name is registered.
#[tokio::test]
async fn the_daemon_advertises_both_server_leg_methods() {
    let slice = Slice::start();
    let mut conn = within(
        "Connection::connect",
        Connection::connect(&socket_path(slice.root())),
    )
    .await
    .expect("connect");
    let result = within(
        "Connection::initialize",
        conn.initialize(
            ClientInfo {
                kind: ClientKind::Cli,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            Identity {
                data_dir: slice.root().to_path_buf(),
                config_dir: slice.root().to_path_buf(),
            },
            &[],
            &[],
        ),
    )
    .await
    .expect("handshake");
    let capabilities: Vec<&str> = result.capabilities.iter().map(String::as_str).collect();

    for method in [FETCH, SEARCH_SERVER] {
        assert!(
            capabilities.contains(&method),
            "{method} must be registered, got {capabilities:?}"
        );
    }
    assert!(
        !capabilities.contains(&"message.list_server"),
        "`mp fetch`'s query was retired with it"
    );
}

// ---------------------------------------------------------------------------
// 2. message.fetch: the parameters
// ---------------------------------------------------------------------------

/// Everything a caller can get wrong about a fetch is `-32602`, and the two
/// account refusals are the read family's.
///
/// The address is the one the overlay has in hand: the account, the sidebar
/// mailbox the hit came from, and the `Message-ID` the server reported. Not a
/// uid, because a server-only hit has none this store knows; not a selector,
/// because a selector names a row and the whole point is that there is not one
/// yet.
///
/// **Fails at HEAD**: every call comes back `-32601`.
#[tokio::test]
async fn a_fetch_validates_its_address() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    for (what, params) in [
        (
            "no account",
            json!({"mailbox": "inbox", "message_id": "<a@b>"}),
        ),
        (
            "no mailbox",
            json!({"account": fixture::ACCOUNT, "message_id": "<a@b>"}),
        ),
        (
            "no message id",
            json!({"account": fixture::ACCOUNT, "mailbox": "inbox"}),
        ),
        (
            "a mailbox the account does not have",
            json!({
                "account": fixture::ACCOUNT,
                "mailbox": fixture::UNKNOWN_MAILBOX,
                "message_id": "<a@b>",
            }),
        ),
        (
            "a message id that is not one",
            json!({"account": fixture::ACCOUNT, "mailbox": "inbox", "message_id": ""}),
        ),
    ] {
        let error = call_err(&mut conn, FETCH, params).await;
        assert_eq!(
            error.code, -32602,
            "{what} is invalid params, got {error:?}"
        );
    }

    let unknown = call_err(
        &mut conn,
        FETCH,
        json!({
            "account": fixture::UNKNOWN_ACCOUNT,
            "mailbox": "inbox",
            "message_id": "<a@b>",
        }),
    )
    .await;
    assert_eq!(unknown.code, ErrorCode::AccountUnknown.code());
    assert_eq!(
        unknown.data,
        Some(json!({"account": fixture::UNKNOWN_ACCOUNT}))
    );
}

/// A message the store already holds is answered from the store, with
/// `already_present: true` and no session at all.
///
/// This is the one success path of `message.fetch` that is reachable with no
/// server, and it is reachable *because* the short-circuit comes before the
/// backend is resolved: `alpha` configures no IMAP at all, so a method that
/// resolved credentials first would fail here.
///
/// **Fails at HEAD**: `-32601`.
#[tokio::test]
async fn fetching_a_message_the_store_already_holds_is_idempotent() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let store = support::read_fixture::store(slice.root(), fixture::ACCOUNT);
    let row = read::list_mailbox(&store, fixture::ACCOUNT, "inbox")
        .expect("the fixture store lists")
        .into_iter()
        .find(|row| !row.message_id.is_empty())
        .expect("the fixture has a message with a Message-ID");

    let started = call(
        &mut conn,
        FETCH,
        json!({
            "account": fixture::ACCOUNT,
            "mailbox": "inbox",
            "message_id": row.message_id,
        }),
    )
    .await;
    let id = operation_id(&started);
    let status = settle(&mut conn, &id).await;
    let result = succeeded(&status);

    assert_keys(result, &FETCH_RESULT, "a settled message.fetch");
    assert_eq!(
        result["already_present"],
        json!(true),
        "a message the store holds is not fetched twice: {result}"
    );
    assert_eq!(
        result["row_id"].as_i64(),
        Some(row.id),
        "the answer names the row the store already had: {result}"
    );
    assert_eq!(result["uid"].as_i64(), Some(row.uid));
    assert_eq!(result["account"], json!(fixture::ACCOUNT));
    assert_eq!(result["mailbox"], json!("inbox"));
    assert_eq!(
        result["selector"]
            .as_str()
            .expect("a stored row has a selector"),
        mailypoppins::selector::Selector::for_message(fixture::ACCOUNT, &row).to_string(),
        "the answer names the row the way every other method names it"
    );
}

/// An account whose credentials cannot be resolved fails the *operation*, not
/// the call: the id is issued, the work starts, and it settles `failed`.
///
/// `gamma` is the fixture's account with a configured server and no
/// credentials, and the refusal it produces is the secret store's own sentence,
/// the one `sync.quick` already reports for it.
///
/// **Fails at HEAD**: `-32601` at the call, so no id is ever issued.
#[tokio::test]
async fn a_fetch_from_an_unreachable_account_settles_as_a_failed_operation() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let started = call(
        &mut conn,
        FETCH,
        json!({
            "account": fixture::SERVER_ACCOUNT,
            "mailbox": fixture::INBOX,
            "message_id": "<only-on-the-server@example.com>",
        }),
    )
    .await;
    let id = operation_id(&started);

    let bootstrap = call(&mut conn, "state.bootstrap", json!({})).await;
    let live = bootstrap["snapshot"]["operations"]
        .as_array()
        .expect("the snapshot lists live operations");
    assert!(
        live.iter().all(|op| op["operation_id"] != json!(id))
            || live
                .iter()
                .any(|op| op["operation_id"] == json!(id) && op["method"] == json!(FETCH)),
        "an operation the snapshot lists names the method that started it: {live:?}"
    );

    let status = settle(&mut conn, &id).await;
    assert_eq!(
        status["state"], "failed",
        "an account with no credentials cannot be fetched from: {status}"
    );
    assert_eq!(status["method"], json!(FETCH));
    let error = &status["error"];
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|m| m.contains(fixture::SERVER_ACCOUNT)),
        "the failure names the account it is about: {error}"
    );
    assert_eq!(
        status["result"],
        json!(null),
        "a failed operation carries an error or a result, never both: {status}"
    );
}

// ---------------------------------------------------------------------------
// 3. message.search_server: the parameters
// ---------------------------------------------------------------------------

/// The search leg validates what a caller can get wrong before it issues an id.
///
/// **Fails at HEAD**: `-32601`.
#[tokio::test]
async fn the_server_search_validates_its_parameters() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    for (what, params) in [
        ("no account", json!({"query": "ledger"})),
        ("no query", json!({"account": fixture::SERVER_ACCOUNT})),
        (
            "a query the grammar cannot parse",
            json!({"account": fixture::SERVER_ACCOUNT, "query": "from:\""}),
        ),
        (
            "an empty mailbox name",
            json!({
                "account": fixture::SERVER_ACCOUNT,
                "query": "ledger",
                "mailboxes": [""],
            }),
        ),
        (
            "a limit that is not a number",
            json!({
                "account": fixture::SERVER_ACCOUNT,
                "query": "ledger",
                "limit": "fifty",
            }),
        ),
        (
            "exclusions that are not strings",
            json!({
                "account": fixture::SERVER_ACCOUNT,
                "query": "ledger",
                "exclude_message_ids": [7],
            }),
        ),
    ] {
        let error = call_err(&mut conn, SEARCH_SERVER, params).await;
        assert_eq!(
            error.code, -32602,
            "{what} is invalid params, got {error:?}"
        );
    }

    // A mailbox the account does not configure is a folder on the server,
    // searched under its own name (PERSO-175): the call is taken, and a name
    // the server does not list fails that one mailbox, not the call.
    let unconfigured = call(
        &mut conn,
        SEARCH_SERVER,
        json!({
            "account": fixture::SERVER_ACCOUNT,
            "query": "ledger",
            "mailboxes": [fixture::UNKNOWN_MAILBOX],
        }),
    )
    .await;
    operation_id(&unconfigured);

    let unknown = call_err(
        &mut conn,
        SEARCH_SERVER,
        json!({"account": fixture::UNKNOWN_ACCOUNT, "query": "ledger"}),
    )
    .await;
    assert_eq!(unknown.code, ErrorCode::AccountUnknown.code());
    assert_eq!(
        unknown.data,
        Some(json!({"account": fixture::UNKNOWN_ACCOUNT}))
    );

    // An account that configures no server at all cannot run a server search,
    // and says so the way a sync of the same account says it.
    let local_only = call_err(
        &mut conn,
        SEARCH_SERVER,
        json!({"account": fixture::ACCOUNT, "query": "ledger"}),
    )
    .await;
    assert_eq!(
        local_only.code,
        ErrorCode::AccountNotReady.code(),
        "a local-only account is `-32006`, as it is for a sync: {local_only:?}"
    );
}

/// An account that cannot be reached settles the operation as `failed`,
/// leaving the local pass's hits alone.
///
/// The whole search failing rather than one mailbox failing is the right
/// answer here: the credential resolution happens once, before any mailbox is
/// selected, so there is nothing partial to report.
///
/// **Fails at HEAD**: `-32601` at the call.
#[tokio::test]
async fn a_server_search_over_an_unreachable_account_settles_as_a_failed_operation() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let started = call(
        &mut conn,
        SEARCH_SERVER,
        json!({
            "account": fixture::SERVER_ACCOUNT,
            "query": "from:ivana ledger",
            "mailboxes": [fixture::INBOX, fixture::EXTRA_MAILBOX],
            "limit": 50,
        }),
    )
    .await;
    let id = operation_id(&started);
    let status = settle(&mut conn, &id).await;

    assert_eq!(
        status["state"], "failed",
        "an account with no credentials cannot be searched: {status}"
    );
    assert_eq!(status["method"], json!(SEARCH_SERVER));
    assert!(
        status["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains(fixture::SERVER_ACCOUNT)),
        "the failure names the account: {status}"
    );
}

/// A server search may not give an account a store.
///
/// The search leg's gate is `syncable_account`, which deliberately admits an
/// account that has never synced: a sync is what creates a store, so requiring
/// one would refuse every first search. That makes every store the method
/// touches an optional one, and `Store::open` is the wrong call for it, because
/// opening *creates*. A search that materialised an empty database would leave
/// `account.list` reporting the account `ready` and every read method answering
/// an empty listing where `-32006` is owed, which is a silent wrong answer
/// rather than a refusal a client can act on.
///
/// What this row can reach offline is the filesystem and the gate, not the
/// resolution itself: `gamma` has no credentials, so the operation settles
/// `failed` before any mailbox answers and `Stream::land` never runs. The
/// assertion is therefore that nothing on the whole path - the dispatch, the
/// validation, the operation, the settle - left a store behind, and that the
/// account still refuses a read afterwards.
#[tokio::test]
async fn a_server_search_never_gives_a_storeless_account_a_store() {
    let slice = Slice::start_without_the_server_account_store();
    let mut conn = slice.connect().await;

    for path in server_account_store_files(slice.root()) {
        assert!(
            !path.exists(),
            "this row starts with no store for {}: {}",
            fixture::SERVER_ACCOUNT,
            path.display()
        );
    }

    // The account is storeless before the search, and the read family says so.
    let before = call_err(
        &mut conn,
        "message.list",
        json!({"account": fixture::SERVER_ACCOUNT, "mailbox": fixture::INBOX}),
    )
    .await;
    assert_eq!(
        before.code,
        ErrorCode::AccountNotReady.code(),
        "a never-synced account has nothing to read: {before:?}"
    );

    let started = call(
        &mut conn,
        SEARCH_SERVER,
        json!({
            "account": fixture::SERVER_ACCOUNT,
            "query": "ledger",
            "mailboxes": [fixture::INBOX, fixture::EXTRA_MAILBOX],
        }),
    )
    .await;
    let id = operation_id(&started);
    let status = settle(&mut conn, &id).await;
    assert!(
        matches!(status["state"].as_str(), Some("succeeded" | "failed")),
        "the search settles either way; what matters is what it left behind: {status}"
    );

    for path in server_account_store_files(slice.root()) {
        assert!(
            !path.exists(),
            "a server search may not create a store for an account that has never \
             synced, and it created {}",
            path.display()
        );
    }

    let after = call_err(
        &mut conn,
        "message.list",
        json!({"account": fixture::SERVER_ACCOUNT, "mailbox": fixture::INBOX}),
    )
    .await;
    assert_eq!(
        after.code,
        ErrorCode::AccountNotReady.code(),
        "the read family still refuses after the search: {after:?}"
    );
    assert_eq!(
        after.data,
        Some(json!({"account": fixture::SERVER_ACCOUNT, "state": "blocked"})),
        "and it refuses with the state account.list reports, not `ready`: {after:?}"
    );
}

/// The settle shape, stated as the assertion it will be the day there is a
/// server to run it against.
///
/// It is written against the *failed* operation above so it runs today: what it
/// pins is that `result` is `null` on a failure and that the key set below is
/// the one a success carries, which the doc and the fixture also carry. The
/// success path itself is NOT TESTABLE offline, and the manual check is in this
/// file's header.
///
/// **Fails at HEAD**: `-32601`.
#[tokio::test]
async fn the_server_search_settle_shape_is_the_documented_one() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let started = call(
        &mut conn,
        SEARCH_SERVER,
        json!({
            "account": fixture::SERVER_ACCOUNT,
            "query": "ledger",
            "exclude_message_ids": ["<already-shown@example.com>"],
        }),
    )
    .await;
    let id = operation_id(&started);
    let status = settle(&mut conn, &id).await;

    assert_keys(
        &status,
        &[
            "operation_id",
            "method",
            "state",
            "scope",
            "progress",
            "result",
            "error",
        ],
        "operation.status",
    );
    assert_eq!(
        status["scope"], "durable",
        "a search a client started must survive that client's socket: {status}"
    );
    match status["state"].as_str() {
        Some("succeeded") => assert_keys(
            &status["result"],
            &SEARCH_RESULT,
            "a settled message.search_server",
        ),
        Some("failed") => assert_eq!(
            status["result"],
            json!(null),
            "a failed operation carries an error and no result: {status}"
        ),
        other => panic!("a settled operation is succeeded or failed, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// A search the server cannot run (PERSO-214)
// ---------------------------------------------------------------------------

/// The read fixture's stores with `alpha` pointed at `server`, and a daemon
/// over them: a plain IMAP account whose local store holds `Bericht über
/// Anträge` from Ivana Hečimović in its Inbox. `None` on a host with no
/// readable machine ID, where the sandbox cannot hold the password
/// (`sync_fixture::seed_secrets`).
fn alpha_on(server: &support::fake_imap::RejectingImapServer) -> Option<(TempDir, DaemonFixture)> {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};

    let tmp = TempDir::new().expect("a temporary server-leg root");
    support::read_fixture::seed(tmp.path());
    let alpha = format!(
        "\n[accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\nusername = \"alpha@example.com\"\n\
         accept_invalid_certs = true\nsync_interval_secs = 0\n",
        server.port()
    );
    let config = support::read_fixture::CONFIG.replacen(
        "default_from = \"alpha@example.com\"\n",
        &format!("default_from = \"alpha@example.com\"\n{alpha}"),
        1,
    );
    std::fs::write(tmp.path().join("config.toml"), config).expect("write config.toml");
    let secrets = EncryptedFileBackend::open(tmp.path().join("secrets.enc")).ok()?;
    secrets
        .set("imap-password-alpha", "hunter2")
        .expect("the sandbox's secrets file takes the password");
    let daemon = DaemonFixture::start(tmp.path());
    Some((tmp, daemon))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// TUM's Exchange answers a search under `CHARSET UTF-8` with `NO
/// [BADCHARSET (US-ASCII)]` in every folder, which read as "No results found"
/// with the mail sitting in the local store (PERSO-214). Such a mailbox is
/// searched in the local store instead, as `has:attachment` is on plain
/// IMAP: the hit is listed, the result header says the local store answered
/// and why, stderr says un-synced mail is not covered, and `--json` says
/// `coverage: "local"` and names the mailbox and the reason.
#[test]
fn a_search_the_server_cannot_run_for_its_charset_is_answered_from_the_store() {
    use support::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.refuse_utf8_search(true);
    let Some((_tmp, daemon)) = alpha_on(&server) else {
        return;
    };

    let out = daemon.mp(&[
        "mail",
        "search",
        "-A",
        "alpha",
        "--mailbox",
        "Inbox",
        "subject:über",
    ]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Bericht über Anträge"),
        "the stored message is the answer: {stdout}"
    );
    assert!(
        stdout.contains(
            "local store only: the server cannot search for non-ASCII text, only in US-ASCII \
             (BADCHARSET)"
        ),
        "the result header says the local store answered and why: {stdout}"
    );
    assert!(
        stderr.contains("Inbox was searched in the local store")
            && stderr.contains("un-synced mail is not covered"),
        "stderr says which mailbox the store answered and what that leaves out: {stderr}"
    );
    assert!(
        !stderr.contains("Search in Inbox failed"),
        "a mailbox the store answered did not fail: {stderr}"
    );

    let out = daemon.mp(&[
        "mail",
        "search",
        "-A",
        "alpha",
        "--mailbox",
        "Inbox",
        "--json",
        "subject:über",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).expect("--json is one JSON object");
    assert_eq!(json["coverage"], json!("local"), "{json}");
    assert_eq!(
        json["local_mailboxes"],
        json!([{
            "mailbox": "Inbox",
            "reason": "the server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)",
        }]),
        "{json}"
    );
    assert_eq!(
        json["messages"][0]["subject"],
        json!("Bericht über Anträge"),
        "{json}"
    );
}

/// Proton Mail Bridge takes a search under `CHARSET UTF-8` and answers it,
/// but misses a non-ASCII word in an RFC 2047-encoded header: `subject:für`
/// found nothing while `subject:Neuigkeiten` found "Neuigkeiten für Sie"
/// (PERSO-324). On a server whose greeting names Bridge, a non-ASCII word in
/// a term matched against the headers is answered from the local store
/// without asking the server, with the same note a `BADCHARSET` gets.
#[test]
fn proton_bridge_answers_non_ascii_header_words_from_the_store() {
    use support::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.set_greeting("Proton Mail Bridge 03.27.01 - gluon session ID 1");
    let Some((_tmp, daemon)) = alpha_on(&server) else {
        return;
    };

    let out = daemon.mp(&[
        "mail",
        "search",
        "-A",
        "alpha",
        "--mailbox",
        "Inbox",
        "--json",
        "subject:über",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let json: Value = serde_json::from_slice(&out.stdout).expect("--json is one JSON object");
    assert_eq!(json["coverage"], json!("local"), "{json}");
    assert_eq!(
        json["local_mailboxes"],
        json!([{
            "mailbox": "Inbox",
            "reason": "Proton Mail Bridge misses non-ASCII words in encoded headers",
        }]),
        "{json}"
    );
    assert_eq!(
        json["messages"][0]["subject"],
        json!("Bericht über Anträge"),
        "{json}"
    );
    assert!(
        server.searches().is_empty(),
        "the server was not asked: {:?}",
        server.searches()
    );

    // An ASCII word, and a non-ASCII one only in the body, still go to the
    // server.
    for query in ["subject:Bericht", "body:über"] {
        let out = daemon.mp(&[
            "mail",
            "search",
            "-A",
            "alpha",
            "--mailbox",
            "Inbox",
            "--json",
            query,
        ]);
        assert_eq!(out.status.code(), Some(0), "{query}: {}", text(&out.stderr));
        let json: Value = serde_json::from_slice(&out.stdout).expect("--json is one JSON object");
        assert!(
            json["local_mailboxes"].as_array().is_none_or(Vec::is_empty),
            "{query}: {json}"
        );
    }
    assert_eq!(server.searches().len(), 2, "{:?}", server.searches());
}

/// A search every mailbox refused, and the store answered none of, has no
/// answer to give: "No results found" with exit 0 read as "no such mail"
/// (PERSO-214). The operation fails instead, naming each mailbox and why, and
/// `mp mail search` exits non-zero with it.
#[test]
fn a_search_every_mailbox_refused_fails_naming_why() {
    use support::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.refuse_searches(Some("NO [UNAVAILABLE] search is down"));
    let Some((_tmp, daemon)) = alpha_on(&server) else {
        return;
    };

    let out = daemon.mp(&["mail", "search", "-A", "alpha", "from:ivana"]);
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_ne!(
        out.status.code(),
        Some(0),
        "a search no mailbox answered did not succeed: stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("No results found"),
        "nothing was searched, so nothing was not found: {stdout}"
    );
    assert!(
        stderr.contains("failed in every mailbox")
            && stderr.contains("Inbox")
            && stderr.contains("search is down"),
        "stderr says what failed, where and why: {stderr}"
    );

    // One mailbox that answers keeps the search a success, the refusals
    // reported beside it.
    server.refuse_searches(None);
    let out = daemon.mp(&[
        "mail",
        "search",
        "-A",
        "alpha",
        "--mailbox",
        "Inbox",
        "from:ivana",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

// ---------------------------------------------------------------------------
// Over the wire (PERSO-210)
// ---------------------------------------------------------------------------

/// The happy paths the module header lists as not testable offline, on an
/// account the fake IMAP server of `tests/support/fake_imap.rs` serves: a
/// search whose hit is on the server and not in the store, and the fetch
/// that brings it in, which is what the overlay's `f` does (the owner's
/// manual check, steps 1, 3 and 4).
mod wire {
    use super::support::wire_fixture::{mail, stdout, WireRoot, ACCOUNT, ARCHIVE, INBOX};
    use super::{call, operation_id, settle, succeeded, within};
    use mp_client::{ClientInfo, ClientKind, Connection, Identity};
    use serde_json::json;

    async fn connect(wire: &WireRoot) -> Connection {
        let mut conn = within(
            "Connection::connect",
            Connection::connect(&super::socket_path(wire.root())),
        )
        .await
        .expect("connect");
        within(
            "Connection::initialize",
            conn.initialize(
                ClientInfo {
                    kind: ClientKind::Cli,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: wire.root().to_path_buf(),
                    config_dir: wire.root().to_path_buf(),
                },
                &[],
                &[],
            ),
        )
        .await
        .expect("handshake");
        conn
    }

    /// A root whose store holds `known`, synced from INBOX, and whose
    /// server's Archive holds `lonely`, filed there after the sync with no
    /// IDLE told of it (the daemon's watcher idles on INBOX, and a wake
    /// would sync it in).
    fn root() -> WireRoot {
        let mut wire = WireRoot::new();
        wire.imap.set_mail(
            INBOX,
            11,
            vec![(
                1,
                mail("known", "ada@example.org", "Known ledger", "in both"),
            )],
        );
        wire.start(&[]);
        wire.sync();
        wire.imap.set_mail(
            ARCHIVE,
            14,
            vec![(
                7,
                mail(
                    "lonely",
                    "bob@example.org",
                    "Lonely ledger",
                    "only on the server",
                ),
            )],
        );
        wire
    }

    /// The server search finds the hit the store lacks, and drops the one
    /// the client already shows, counting it; `mp mail search --local` does not
    /// see it, and `mp mail search` does.
    #[tokio::test]
    async fn a_server_search_finds_a_message_the_store_does_not_hold() {
        let wire = root();
        let local = stdout(&wire.mp(&["mail", "search", "--local", "subject:ledger"]));
        assert!(
            local.contains("known@example.org") && !local.contains("lonely@example.org"),
            "{local}"
        );
        let both = stdout(&wire.mp(&["mail", "search", "subject:ledger"]));
        assert!(
            both.contains("Selector: mp://wire/archive/lonely@example.org")
                && both.contains("only on the server"),
            "{both}"
        );

        let mut conn = connect(&wire).await;
        let started = call(
            &mut conn,
            "message.search_server",
            json!({
                "account": ACCOUNT,
                "query": "subject:ledger",
                "exclude_message_ids": ["<known@example.org>"],
            }),
        )
        .await;
        let id = operation_id(&started);
        let status = settle(&mut conn, &id).await;
        let result = succeeded(&status);
        assert_eq!(result["hits"], 1, "{result}");
        assert_eq!(result["deduplicated"], 1, "{result}");
        assert_eq!(result["coverage"], "server");
        assert_eq!(result["unreachable"], json!([]));
    }

    /// A server search hit names the copy it was found in: a self-sent
    /// message the store holds in the inbox and in sent, searched in Sent by
    /// any of the mailbox's names, comes back with the sent copy's selector
    /// and row, though the sidebar reports the hit under its label "Sent"
    /// and the store keys the row `sent`.
    #[test]
    fn a_server_search_hit_names_the_copy_in_the_mailbox_it_was_found_in() {
        use super::support::wire_fixture::SENT;

        let mut wire = WireRoot::new();
        let raw = mail("self", "wire@example.com", "Self-sent ledger", "to myself");
        wire.imap.set_mail(INBOX, 11, vec![(1, raw.clone())]);
        wire.imap.set_mail(SENT, 12, vec![(4, raw)]);
        wire.start(&[]);
        wire.sync();
        assert_eq!(wire.local("sent").len(), 1, "the store holds the sent copy");

        for mailbox in ["sent", "Sent"] {
            let out = wire.mp(&[
                "mail",
                "search",
                "--mailbox",
                mailbox,
                "--json",
                "subject:ledger",
            ]);
            assert!(out.status.success(), "{out:?}");
            let answer: serde_json::Value =
                serde_json::from_slice(&out.stdout).expect("search --json");
            let hits = answer["messages"].as_array().expect("messages");
            assert_eq!(hits.len(), 1, "{answer}");
            assert_eq!(hits[0]["mailbox"], "sent", "{answer}");
            assert_eq!(
                hits[0]["selector"], "mp://wire/sent/self@example.org",
                "--mailbox {mailbox}: {answer}"
            );
        }
    }

    /// PERSO-211: the server search asks a server in Gmail's own search
    /// language (`X-GM-RAW`) when the server offered `X-GM-EXT-1` to the
    /// account's pooled connection, the answer a fetched message's thread id
    /// goes by, and in plain IMAP keys when it did not; either way it finds
    /// the hit in the store and the one only the server holds.
    #[tokio::test]
    async fn a_server_search_speaks_gmail_to_a_server_that_offered_its_extensions() {
        for gmail in [true, false] {
            let mut wire = WireRoot::new();
            wire.imap.set_gmail(gmail);
            wire.imap.set_mail(
                INBOX,
                11,
                vec![(
                    1,
                    mail("known", "ada@example.org", "Known ledger", "in both"),
                )],
            );
            wire.start(&[]);
            // The pass's pooled login is what reads the capabilities.
            wire.sync();
            wire.imap.set_mail(
                ARCHIVE,
                14,
                vec![(
                    7,
                    mail(
                        "lonely",
                        "bob@example.org",
                        "Lonely ledger",
                        "on the server",
                    ),
                )],
            );

            let mut conn = connect(&wire).await;
            let started = call(
                &mut conn,
                "message.search_server",
                json!({"account": ACCOUNT, "query": "subject:ledger"}),
            )
            .await;
            let status = settle(&mut conn, &operation_id(&started)).await;
            let result = succeeded(&status);
            assert_eq!(result["hits"], 2, "Gmail: {gmail}: {result}");
            assert_eq!(result["unreachable"], json!([]), "Gmail: {gmail}");

            let searches: Vec<String> = wire
                .imap
                .searches()
                .into_iter()
                .map(|(_, line)| line)
                .filter(|line| line.contains("ledger"))
                .collect();
            assert!(!searches.is_empty(), "the server was searched");
            for line in &searches {
                assert_eq!(
                    line.contains("X-GM-RAW \"subject:ledger\""),
                    gmail,
                    "Gmail: {gmail}: {line}"
                );
            }
        }
    }

    /// PERSO-211: a hit fetched into the store from a Gmail server is asked
    /// its thread id with its bytes, so it joins the conversation of the
    /// stored message Gmail files it with, though no header links the two.
    #[tokio::test]
    async fn a_gmail_hit_fetched_into_the_store_joins_its_conversation() {
        let mut wire = WireRoot::new();
        wire.imap.set_gmail(true);
        wire.imap.set_thread_id("<known@example.org>", 77);
        wire.imap.set_thread_id("<lonely@example.org>", 77);
        wire.imap.set_mail(
            INBOX,
            11,
            vec![(
                1,
                mail("known", "ada@example.org", "Known ledger", "in both"),
            )],
        );
        wire.start(&[]);
        wire.sync();
        wire.imap.set_mail(
            ARCHIVE,
            14,
            vec![(
                7,
                mail(
                    "lonely",
                    "bob@example.org",
                    "Lonely ledger",
                    "on the server",
                ),
            )],
        );

        let mut conn = connect(&wire).await;
        let fetch =
            json!({"account": ACCOUNT, "mailbox": "archive", "message_id": "<lonely@example.org>"});
        let started = call(&mut conn, "message.fetch", fetch).await;
        let status = settle(&mut conn, &operation_id(&started)).await;
        assert_eq!(succeeded(&status)["already_present"], false, "{status}");

        let row: (String, Option<String>) = wire
            .store()
            .conn()
            .query_row(
                "SELECT thread_id, conversation_id FROM messages
                 WHERE mailbox = 'archive' AND message_id = '<lonely@example.org>'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the fetched row");
        assert_eq!(
            row,
            ("<known@example.org>".to_string(), Some("77".to_string()))
        );
    }

    /// `message.fetch`, the overlay's `f`: the server-only hit comes into the
    /// store under the server's UID and becomes a row with a selector, and a
    /// second fetch answers with that row, already present, and opens no
    /// session.
    #[tokio::test]
    async fn fetching_a_server_only_hit_brings_it_into_the_store_once() {
        let wire = root();
        let mut conn = connect(&wire).await;
        let fetch =
            json!({"account": ACCOUNT, "mailbox": "archive", "message_id": "<lonely@example.org>"});

        let started = call(&mut conn, "message.fetch", fetch.clone()).await;
        let status = settle(&mut conn, &operation_id(&started)).await;
        let first = succeeded(&status).clone();
        assert_eq!(first["already_present"], false, "{first}");
        assert_eq!(first["uid"], 7, "the server's UID");
        assert_eq!(first["selector"], "mp://wire/archive/lonely@example.org");
        assert_eq!(
            wire.local("archive"),
            vec![(7, "<lonely@example.org>".to_string())]
        );

        let logins = wire.imap.logins();
        let started = call(&mut conn, "message.fetch", fetch).await;
        let status = settle(&mut conn, &operation_id(&started)).await;
        let again = succeeded(&status);
        assert_eq!(again["already_present"], true, "{again}");
        assert_eq!(again["row_id"], first["row_id"]);
        assert_eq!(
            wire.imap.logins(),
            logins,
            "no session for a row the store holds"
        );
    }
}
