//! The two `message.*` operations that open a session on the account's mail
//! server: `message.search_server` and `message.fetch` (P5-U10c, #0126,
//! `LST-08` and `LST-09`).
//!
//! They were the TUI search overlay's server leg, moved off the client's own
//! background thread: `src/tui/helpers.rs`'s `lib_do_multi_search` and the
//! `f` key of `src/tui/actions.rs`, which asked the server for the uid of one
//! Message-ID and ingested the bytes it got back. The search is `mp mail search`'s
//! and the desktop's server leg too (`LST-06`).
//!
//! The search leg is `message.search_server` rather than `message.list_server`
//! because P4-U10 had given that name to `mp fetch`'s one-mailbox query; both
//! were retired on 2026-10-22 as a duplicate of `mp mail search --mailbox`, which
//! runs here.
//!
//! # Why operations rather than queries
//!
//! A server search is seconds of network per mailbox and a fetch is a round
//! trip plus an ingest, so both answer at once with `{operation_id}` and do
//! the work in the background. Both are `Durable`: a search a user started
//! must not be torn down because the window that started it went away, and a
//! fetch that has written a row has nothing to be cancelled back to.
//!
//! # What streams
//!
//! One `state.event` of kind `message.server_hit` per hit, payload
//! `{operation_id, hit}`, so the overlay fills in as the mailboxes answer
//! rather than painting one batch at the end. The operation id is on the
//! payload because a fast retype leaves two searches in flight, which is the
//! problem the overlay's own generation counter solves client-side.
//!
//! # What fails, and what does not
//!
//! A mailbox the server refuses does not fail the search: the in-process leg
//! logged a warning per mailbox and kept going, because four folders of
//! answers are worth having when the fifth is refused. `unreachable` is that
//! list and the operation still succeeds. What does fail it is a credential
//! that cannot be resolved, which happens once, before any mailbox is
//! selected, and every mailbox refusing with none answered from the store
//! (PERSO-214): there is no answer then, and the error names each mailbox and
//! why rather than settling as zero hits.
//!
//! # What the limit means
//!
//! `limit` is the number of hits the whole search answers with (PERSO-175):
//! every mailbox is asked for its newest `limit` matches as stubs (its oldest
//! under `order: "oldest"`), the stubs are merged in that order and cut to
//! `limit`, and only the survivors are downloaded whole, mailbox by mailbox
//! ([`crate::server_search`]). The settle says when the answer is cut,
//! `truncated`, and when Microsoft Graph's `$search` cap cut it, `capped`.
//! `mp mail search`, the TUI overlay and the desktop search bar all read the
//! answer from this one call.
//!
//! # What order the hits are in
//!
//! The hits stream as each mailbox's survivors land, so the stream is in no
//! useful order. Each event numbers its hit (`seq`), and the settle's
//! `hit_order` lists those numbers in the `order` asked for (PERSO-273):
//! newest first when none is named, oldest first, or for `relevance` newest
//! first, since a mail server gives no score, and the settle's `order` says
//! which one it applied. Every client lays the hits out by it rather than
//! sorting them itself.
//!
//! # What the settle says about coverage
//!
//! A plain IMAP server has no search key for `has:attachment`, so the leg
//! keeps the hits the local store marks as carrying an attachment and the
//! settle names the term in `local_terms` with `coverage: "local"`
//! (PERSO-131), the two fields `mp mail search --json` carries (PERSO-122): an
//! un-synced message cannot be among those hits, and a client says so beside
//! its count.
//!
//! A mailbox whose server refuses the search for its charset (TUM's Exchange
//! answers `CHARSET UTF-8` with `NO [BADCHARSET]`) is searched in the local
//! store instead ([`crate::server_search::StoreFallback`]), and the settle
//! names it in `local_mailboxes` with the refusal's sentence, `coverage:
//! "local"` again (PERSO-214): before, such a search listed the mailbox as
//! unreachable and read as "no results" with the mail in the store.

use std::collections::HashSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{json, Value};

use mp_protocol::listing::{
    LocalMailbox, MessageFlags, SearchCoverage, SearchOrder, ServerSearchHit, ServerSearchHitEvent,
    ServerSearchSettled, UnreachableMailbox,
};
use mp_protocol::RpcError;

use crate::config::{AccountConfig, AuthMethod};
use crate::daemon::state::events::Event;
use crate::daemon::state::{CanonicalState, Change};
use crate::parse::resolve_date;
use crate::parse::FetchedEmail;
use crate::selector::Selector;
use crate::server_search::{
    two_phase, Cut, GraphSearch, ImapSearch, Scope, SearchSink, StoreFallback,
};
use crate::store::{read, BlobStore, Store};

use super::super::config::ConfigStore;
use super::super::dispatch::{
    CancelToken, ClientCtx, Dispatcher, DomainError, Method, MethodKind, MethodSpec, Outcome,
};
use super::super::operations::{OperationHandle, OperationRegistry};
use super::super::state::ConnectionId;
use super::{internal, invalid_params, only_params, string_param};

/// The event kind one streamed hit travels as.
///
/// A lifecycle event: a hit is a fact about a moment in one search, two hits
/// never merge, and no snapshot brings one back, exactly as an
/// `operation.progress` report does not.
const KIND_SERVER_SEARCH_HIT: &str = "message.server_hit";

/// The number of hits a search answers with when the caller names none.
const DEFAULT_SEARCH_LIMIT: usize = 50;

/// The two methods, in method-name order.
pub const MESSAGE_SERVER_LEG_METHOD_SPECS: [MethodSpec; 2] = [
    MethodSpec::new("message.fetch", MethodKind::Operation, 1),
    MethodSpec::new("message.search_server", MethodKind::Operation, 1),
];

/// One of the two, selected by its own [`MethodSpec`].
pub struct MessageServerLeg {
    /// Which of [`MESSAGE_SERVER_LEG_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload is visible to the next call.
    pub config: Arc<ConfigStore>,
    /// Where a fetch that wrote a row publishes the counts change it owes.
    pub canonical: Arc<CanonicalState>,
    /// The registry the operation is started in.
    pub operations: Arc<OperationRegistry>,
}

impl Method for MessageServerLeg {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let snapshot = self.config.snapshot();
            let fetch = self.spec.name == "message.fetch";
            // Everything a caller can get wrong is answered here, before an id
            // is issued: an operation whose parameters are wrong is a refusal
            // a client has to unpick, not work that started.
            let request = if fetch {
                Request::Fetch(fetch_request(&params, &snapshot)?)
            } else {
                Request::Search(search_request(&params, &snapshot)?)
            };
            let (id, handle) = self.operations.start(
                ConnectionId(ctx.connection_id),
                self.spec.cancel_scope,
                self.spec.name,
            );
            let canonical = Arc::clone(&self.canonical);
            match request {
                Request::Fetch(request) => {
                    tokio::spawn(run_fetch(request, handle, canonical));
                }
                Request::Search(request) => {
                    tokio::spawn(run_search(request, handle, canonical));
                }
            }
            Ok(Outcome::query(json!({"operation_id": id.as_str()})))
        })
    }
}

/// Register the two operations on `dispatcher`.
pub fn register(
    dispatcher: &mut Dispatcher,
    config: Arc<ConfigStore>,
    canonical: Arc<CanonicalState>,
    operations: Arc<OperationRegistry>,
) {
    for spec in MESSAGE_SERVER_LEG_METHOD_SPECS {
        dispatcher.register(Arc::new(MessageServerLeg {
            spec,
            config: Arc::clone(&config),
            canonical: Arc::clone(&canonical),
            operations: Arc::clone(&operations),
        }));
    }
}

/// One validated request, whichever method took it.
enum Request {
    Fetch(FetchRequest),
    Search(SearchRequest),
}

// ---------------------------------------------------------------------------
// message.fetch
// ---------------------------------------------------------------------------

/// One validated `message.fetch`.
struct FetchRequest {
    account: AccountConfig,
    /// The `messages.mailbox` key the row is recorded under.
    mailbox: String,
    /// The server mailbox the round trip selects, which falls back to the
    /// mailbox key for an account that maps it to no other name.
    server_name: String,
    /// The Graph folder id the listing holds for that folder, which the
    /// lookup addresses it by instead of resolving its name (#0141).
    folder_id: Option<String>,
    message_id: String,
    secrets: crate::secrets::SecretsBackendKind,
}

/// Validate one fetch.
///
/// The address is the one a server-only hit has in hand: the account, the
/// mailbox the hit came from, and the `Message-ID` the server reported. Not a
/// uid, because the store has none for it; not a selector, because a selector
/// names a row and the whole point is that there is not one yet.
fn fetch_request(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<FetchRequest, RpcError> {
    only_params(
        "message.fetch",
        params,
        &["account", "mailbox", "message_id"],
    )?;
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(&snapshot.accounts, &name)?;
    let wanted = string_param(params, "mailbox")?;
    // The fetch files what it gets under this folder: an unreadable
    // catalogue, a read pool that stayed busy among the reasons, is an error
    // rather than a folder guessed from the configured mailboxes alone.
    let catalogue = crate::catalogue::Catalogue::try_load(account)
        .map_err(|e| internal(format!("reading the mailboxes of {}: {e:#}", account.name)))?;
    let (mailbox, server_name) = fetch_storage(account, &catalogue, &wanted)?;
    let folder_id = catalogue
        .folders
        .iter()
        .find(|f| f.key == mailbox && !f.missing)
        .and_then(|f| f.id.clone());
    let message_id = string_param(params, "message_id")?;
    if message_id.trim().is_empty() {
        return Err(invalid_params(
            "message_id is the Message-ID header of the message to fetch",
        ));
    }
    Ok(FetchRequest {
        account: account.clone(),
        mailbox,
        server_name,
        folder_id,
        message_id,
        secrets: snapshot.config.secrets_backend,
    })
}

/// The store key a fetched hit is filed under and the server folder it is
/// fetched from, for the mailbox name the hit was reported under (#0141).
///
/// A sidebar mailbox first, by key, label or server name, which is what a hit
/// from a configured or a synced folder carries. Then any folder the server
/// lists, whatever its policy: a hit from a `status-only` folder (a Proton
/// label, the trash) or an `ignore` one (Proton's All Mail, an Exchange
/// non-mail folder) is stored under that folder's own key, where its selector
/// and the local search find it; nothing syncs an `ignore` folder, so such a
/// row stays as fetched. Refused: a name the last listing did not have, and
/// one that would land the row in a role's or the local Drafts' mailbox.
pub(super) fn fetch_storage(
    account: &AccountConfig,
    catalogue: &crate::catalogue::Catalogue,
    wanted: &str,
) -> Result<(String, String), RpcError> {
    if wanted.trim().is_empty() {
        return Err(invalid_params("mailbox names the folder the hit came from"));
    }
    // A folder the server spells exactly so first: a hit is reported under
    // its server name when the sidebar does not list it, and that name may
    // repeat a sidebar label (a plain `Sent` beside the `\Sent` folder).
    if catalogue
        .folders
        .iter()
        .any(|f| f.server == wanted && !f.listed())
    {
        return catalogue.storage_for(wanted).map_err(invalid_params);
    }
    if let Ok(key) = super::message::resolve_in(account, catalogue, wanted) {
        let server = catalogue.server_for_key(&key);
        return Ok((key, server));
    }
    catalogue.storage_for(wanted).map_err(invalid_params)
}

/// One fetch, from the idempotence check to the ingested row.
///
/// The short-circuit comes first and before the backend is resolved, which is
/// both a contract and the only reason any success path of this method is
/// reachable in a test with no server: a message the account's store already
/// holds is answered from that store with `already_present: true` and opens no
/// session at all. A client that raced a sync would otherwise be handed an
/// error for the state it wanted.
async fn run_fetch(request: FetchRequest, handle: OperationHandle, canonical: Arc<CanonicalState>) {
    handle.set_running();
    match fetch_into_store(request, &canonical).await {
        Ok(settled) => handle.succeed(settled),
        Err(e) => handle.fail(DomainError::from(e)),
    }
}

/// Restore the row a delete the server refused had dropped (PERSO-210): the
/// copy of `message_id` in `mailbox` (a mailbox key) of `account` that the
/// delete op named (`copy`), resolved on the server as the op's executor
/// resolved it ([`crate::imap_client::fetch_resolved_copy`]) and ingested
/// under the UID the server holds it at, for a caller that is no operation.
/// Logs what it came to.
///
/// The row is judged present by its mailbox and UID, not by its Message-ID
/// across the account as `message.fetch` judges a search hit: the same
/// message in Sent, in Archive or as a twin in the same mailbox is another
/// row and restores nothing. A twin is no rebind candidate either, its UID
/// being one the server still lists ([`crate::ingest::RebindPolicy`]), and
/// a message of another Message-ID found at the row's old UID is never
/// taken for it.
pub(crate) async fn restore_deleted_row(
    snapshot: &super::super::config::Snapshot,
    account: &str,
    mailbox: &str,
    uid: i64,
    message_id: &str,
    copy: Option<&crate::ops::ServerCopy>,
    canonical: &Arc<CanonicalState>,
) {
    let params = json!({"account": account, "mailbox": mailbox, "message_id": message_id});
    match restore(snapshot, &params, uid, copy, canonical).await {
        Ok(Restored::Row(selector)) => {
            log::info!("[mutation] {selector} is back in the store from the server")
        }
        Ok(Restored::Present) => log::info!(
            "[mutation] {account}/{mailbox} UID {uid} is in the store; nothing to restore"
        ),
        Ok(Restored::NotOnServer) => log::warn!(
            "[mutation] the server holds no copy of {message_id} in {account}/{mailbox} any \
             more, though it refused the delete; nothing to restore"
        ),
        Ok(Restored::Unsettled) => log::warn!(
            "[mutation] {account}/{mailbox} holds copies of {message_id} that cannot be told \
             apart from the deleted one; none is restored, and a sync that lists the mailbox \
             brings back what the server holds"
        ),
        Err(e) => log::warn!(
            "[mutation] could not fetch {message_id} of {account}/{mailbox} back from the \
             server; a sync that lists the mailbox brings back what the server holds: {}",
            e.message
        ),
    }
}

/// What [`restore`] came to.
enum Restored {
    /// The row restored, by its selector.
    Row(String),
    /// The store holds the row's mailbox and UID already.
    Present,
    /// The server has no copy of the message in the mailbox.
    NotOnServer,
    /// Copies the deleted one cannot be told apart from.
    Unsettled,
}

/// [`restore_deleted_row`]'s work.
async fn restore(
    snapshot: &super::super::config::Snapshot,
    params: &Value,
    uid: i64,
    copy: Option<&crate::ops::ServerCopy>,
    canonical: &Arc<CanonicalState>,
) -> Result<Restored, RpcError> {
    let request = fetch_request(params, snapshot)?;
    let name = request.account.name.clone();
    let store = Store::open(crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let copies = read::find_by_message_id(&store, &name, &request.message_id).map_err(|e| {
        internal(format!(
            "looking up {} in {name}: {e:#}",
            request.message_id
        ))
    })?;
    let twins: std::collections::HashSet<i64> = copies
        .iter()
        .filter(|row| row.mailbox == request.mailbox)
        .map(|row| row.uid)
        .collect();
    if twins.contains(&uid) {
        return Ok(Restored::Present);
    }
    super::open_secrets(&name, request.secrets)?;
    let (uid, raw, email, threading) = if request.account.auth_method == AuthMethod::Graph {
        // A Graph row's UID is the hash of its Message-ID, so the copy the
        // Message-ID names is the one deleted.
        let f = graph_fetch(&request)
            .await
            .map_err(|e| super::server_error(&name, &e))?;
        (f.uid, f.raw, f.email, f.threading)
    } else {
        let imap = crate::config::ImapConfig::load(&request.account)
            .map_err(|e| super::server_error(&name, &e))?;
        let found = crate::imap_client::fetch_resolved_copy(
            &imap,
            &request.server_name,
            &request.message_id,
            copy,
        )
        .await
        .map_err(|e| super::server_error(&name, &e))?;
        match found {
            crate::imap_client::ResolvedCopy::Found {
                uid,
                raw,
                email,
                conversation_id,
            } => (
                i64::from(uid),
                Some(raw),
                *email,
                crate::ingest::ThreadHints::conversation(conversation_id.as_deref()),
            ),
            crate::imap_client::ResolvedCopy::Gone => return Ok(Restored::NotOnServer),
            crate::imap_client::ResolvedCopy::Unsettled => return Ok(Restored::Unsettled),
        }
    };
    if twins.contains(&uid) {
        return Ok(Restored::Present);
    }
    let fetched = Fetched {
        uid,
        raw,
        email,
        threading,
    };
    land_restored(&store, &name, &request.mailbox, &fetched, &twins, canonical)
}

/// [`restore`]'s write once the server handed the copy back: ingest it into
/// `mailbox` of `account` on `store`, beside the `twins` the store holds
/// there, publish the mailbox's counts and its `list.patch`, and answer the
/// row by its selector.
fn land_restored(
    store: &Store,
    account: &str,
    mailbox: &str,
    fetched: &Fetched,
    twins: &HashSet<i64>,
    canonical: &Arc<CanonicalState>,
) -> Result<Restored, RpcError> {
    let blobs = BlobStore::for_account(account);
    // Counted from before the ingest commits until its patch is published
    // (D3g).
    let change = crate::daemon::list_patch::begin(canonical, account);
    let outcome = crate::ingest::ingest_message_threaded(
        store,
        &blobs,
        &crate::ingest::IngestInput {
            account,
            mailbox,
            uid: fetched.uid,
            email: &fetched.email,
            raw: fetched.raw.as_deref(),
        },
        &crate::ingest::RebindPolicy::UnlessListed(twins),
        fetched.threading.as_ref(),
    )
    .map_err(|e| internal(format!("{e:#}")))?;
    let row = read::find_by_id(store, outcome.row_id)
        .map_err(|e| internal(format!("{e:#}")))?
        .ok_or_else(|| internal("the restored row vanished".to_string()))?;
    if let Ok(counts) = read::mailbox_read_counts(store, account) {
        if let Some((name, counts)) = counts.into_iter().find(|(m, _)| m == mailbox) {
            canonical.apply(Change::MailboxCounts {
                account: account.to_string(),
                mailbox: name,
                total: counts.total as u64,
                unread: counts.unread as u64,
                badge: counts.total as u64,
            });
        }
    }
    crate::daemon::list_patch::enqueue_batch(
        canonical,
        crate::daemon::list_patch::Job::ingested(
            store.path().to_path_buf(),
            account,
            mailbox,
            &outcome,
        ),
        change,
    );
    // Restored beside a twin, the copy is named with its UID (PERSO-340). The
    // row is back either way, so a failed probe names it by the bare selector
    // rather than reporting a restore that did happen as a failed fetch.
    let selector = crate::selector::of_row(store, account, &row).unwrap_or_else(|e| {
        log::warn!("[mutation] the copies of message {}: {e:#}", row.id);
        Selector::for_message(account, &row)
    });
    Ok(Restored::Row(selector.to_string()))
}

/// [`run_fetch`]'s work: the settled answer, or the refusal.
async fn fetch_into_store(
    request: FetchRequest,
    canonical: &Arc<CanonicalState>,
) -> Result<Value, RpcError> {
    let name = request.account.name.clone();

    if let Some(settled) = held_row(&name, &request.message_id)? {
        return Ok(settled);
    }

    super::open_secrets(&name, request.secrets)?;

    let fetched = if request.account.auth_method == AuthMethod::Graph {
        graph_fetch(&request).await
    } else {
        imap_fetch(&request).await
    };
    let Fetched {
        uid,
        raw,
        email,
        threading,
    } = match fetched {
        Ok(fetched) => fetched,
        Err(e) => return Err(super::server_error(&name, &e)),
    };

    // Graph already carries the whole payload and ingests under the synthetic
    // uid derived from the Message-ID; plain IMAP needs the uid the mailbox
    // holds the message under, since a made-up one would be pruned or
    // duplicated by the next sync.
    let ingested = ingest(
        &name,
        &request.mailbox,
        uid,
        &email,
        raw.as_deref(),
        threading.as_ref(),
        canonical,
    );
    let (row_id, selector, published) = ingested.map_err(|e| internal(format!("{e:#}")))?;
    if let Some(change) = published {
        canonical.apply(change);
    }
    Ok(json!({
        "account": name,
        "mailbox": request.mailbox,
        "uid": uid,
        "row_id": row_id,
        "selector": selector,
        "already_present": false,
    }))
}

/// The settled answer for a message the store already holds, or `None`.
///
/// The row is looked up by `Message-ID` across the account rather than within
/// the named mailbox: the question the overlay's guard asks is "can I already
/// see this message", and a copy filed in Archive answers it as well as one in
/// the Inbox. The answer names the mailbox the row is actually in, because
/// that is the row the client is being handed, and its selector is that
/// copy's own, UID included when its mailbox holds a twin (PERSO-340).
///
/// [`Store::open`] is right here and wrong in [`Stream::land`]: this method's
/// gate is [`super::account::ready_account`], so the store existed and probed
/// clean before the operation was ever started, and the same holds for
/// [`ingest`] below. Nothing on this path can create a store for an account
/// that has never synced.
fn held_row(account: &str, message_id: &str) -> Result<Option<Value>, RpcError> {
    let store = Store::open(crate::config::store_path(account))
        .map_err(|e| internal(format!("opening the store of {account}: {e:#}")))?;
    let rows = read::find_by_message_id(&store, account, message_id)
        .map_err(|e| internal(format!("looking up {message_id} in {account}: {e:#}")))?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let selector = crate::selector::of_row(&store, account, row).map_err(|e| {
        internal(format!(
            "reading the copies of {account}:{}/{}: {e:#}",
            row.mailbox, row.uid
        ))
    })?;
    Ok(Some(json!({
        "account": account,
        "mailbox": row.mailbox,
        "uid": row.uid,
        "row_id": row.id,
        "selector": selector.to_string(),
        "already_present": true,
    })))
}

/// One message a server handed `message.fetch`, as ingest takes it.
struct Fetched {
    uid: i64,
    /// The RFC822 bytes, which IMAP has and Graph does not.
    raw: Option<Vec<u8>>,
    email: FetchedEmail,
    /// The threading signals the raw bytes do not carry: the Graph hit's
    /// `In-Reply-To`, `References` and `conversationId` (PERSO-147), a Gmail
    /// message's thread id (PERSO-211).
    threading: Option<crate::ingest::ThreadHints>,
}

/// The uid, the raw bytes and the parsed message one IMAP server holds under
/// `message_id`, and the thread id a Gmail server files it under.
async fn imap_fetch(request: &FetchRequest) -> anyhow::Result<Fetched> {
    let server_name = request.server_name.clone();
    let imap = crate::config::ImapConfig::load(&request.account)?;
    let mut session = crate::imap_client::open_imap_session(&imap).await?;
    let found = crate::imap_client::fetch_raw_by_message_id(
        &mut session,
        &server_name,
        &request.message_id,
    )
    .await;
    session.logout().await.ok();
    let (uid, raw, email, conversation_id) =
        found?.ok_or_else(|| anyhow::anyhow!("the server no longer has that message"))?;
    Ok(Fetched {
        uid: uid as i64,
        raw: Some(raw),
        email,
        threading: crate::ingest::ThreadHints::conversation(conversation_id.as_deref()),
    })
}

/// The same, over Graph, which carries the whole payload already and keys the
/// row by the synthetic uid ingest derives from the Message-ID.
///
/// The lookup asks for the threading signals the sync download asks for
/// (PERSO-147), so the row threads at ingest and reads as asked; without them
/// it would root its own thread and the next sync's re-thread would list its
/// whole folder to settle this one row.
async fn graph_fetch(request: &FetchRequest) -> anyhow::Result<Fetched> {
    let folder = request
        .folder_id
        .clone()
        .unwrap_or_else(|| request.server_name.clone());
    let config = crate::config::GraphConfig::load(&request.account)?;
    let client = crate::graph::GraphClient::new_async(&config).await?;
    let query = crate::search::Query {
        message_id: Some(request.message_id.clone()),
        ..Default::default()
    };
    let found = client
        .search_messages_threaded(&query, Some(&folder), 1)
        .await?;
    let hit = found
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("the server no longer has that message"))?;
    Ok(Fetched {
        uid: crate::ingest::graph_uid(&request.message_id),
        raw: None,
        email: hit.email,
        threading: Some(hit.threading),
    })
}

/// Ingest one fetched message, answering the row it landed as, its selector,
/// and the counts change the mailbox owes.
///
/// A fetch that wrote a row hands the mailbox's `list.patch` to the
/// account's publisher, an insert of the row or an update of the one it
/// rewrote, and its caller publishes the counts change; a fetch that found
/// the message already there never reaches here and publishes nothing,
/// having changed nothing.
fn ingest(
    account: &str,
    mailbox: &str,
    uid: i64,
    email: &FetchedEmail,
    raw: Option<&[u8]>,
    threading: Option<&crate::ingest::ThreadHints>,
    canonical: &Arc<CanonicalState>,
) -> anyhow::Result<(i64, String, Option<Change>)> {
    let store = Store::open(crate::config::store_path(account))?;
    let blobs = BlobStore::for_account(account);
    // Counted from before the ingest commits until its patch is published
    // (D3g).
    let unpublished = crate::daemon::list_patch::begin(canonical, account);
    let (outcome, selector, change) =
        ingest_into(&store, &blobs, account, mailbox, uid, email, raw, threading)?;
    crate::daemon::list_patch::enqueue_batch(
        canonical,
        crate::daemon::list_patch::Job::ingested(
            store.path().to_path_buf(),
            account,
            mailbox,
            &outcome,
        ),
        unpublished,
    );
    Ok((outcome.row_id, selector, change))
}

/// [`ingest`] into a store already open, which is the part a test can drive,
/// answering the ingest's outcome where [`ingest`] answers the row id.
#[allow(clippy::too_many_arguments)]
fn ingest_into(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    mailbox: &str,
    uid: i64,
    email: &FetchedEmail,
    raw: Option<&[u8]>,
    threading: Option<&crate::ingest::ThreadHints>,
) -> anyhow::Result<(crate::ingest::IngestOutcome, String, Option<Change>)> {
    let outcome = crate::ingest::ingest_message_threaded(
        store,
        blobs,
        &crate::ingest::IngestInput {
            account,
            mailbox,
            uid,
            email,
            raw,
        },
        &crate::ingest::RebindPolicy::Always,
        threading,
    )?;
    // The landed copy's own selector, UID included beside a twin (PERSO-340).
    let selector = match read::find_by_id(store, outcome.row_id)? {
        Some(row) => crate::selector::of_row(store, account, &row)?.to_string(),
        None => String::new(),
    };
    let change = read::mailbox_read_counts(store, account)
        .ok()
        .and_then(|counts| {
            counts
                .into_iter()
                .find(|(name, _)| name == mailbox)
                .map(|(name, counts)| Change::MailboxCounts {
                    account: account.to_string(),
                    mailbox: name,
                    total: counts.total as u64,
                    unread: counts.unread as u64,
                    // What the sidebar prints beside the label, which is the
                    // total (`src/daemon/methods/mailbox.rs`).
                    badge: counts.total as u64,
                })
        });
    Ok((outcome, selector, change))
}

// ---------------------------------------------------------------------------
// message.search_server
// ---------------------------------------------------------------------------

/// One mailbox a search runs against: the store key a caller may name it by,
/// the sidebar label the hits are reported under, the server name the
/// session selects, and on Graph the folder id the listing holds, which a
/// search addresses the folder by without looking its name up (#0141).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchTarget {
    slug: String,
    label: String,
    server_name: String,
    folder_id: Option<String>,
}

impl SearchTarget {
    fn names(&self) -> mp_protocol::state::MailboxNames<'_> {
        mp_protocol::state::MailboxNames {
            slug: &self.slug,
            label: &self.label,
            server: Some(&self.server_name),
        }
    }
}

/// The label a Graph search across every folder is reported under when it
/// fails as a whole; its hits are listed under their own folders.
const EVERY_FOLDER_LABEL: &str = "every folder";

/// What one validated search runs against.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Targets {
    /// These mailboxes, one first-pass query each.
    Mailboxes(Vec<SearchTarget>),
    /// Every folder of a Graph account in one query, the default when the
    /// caller names no mailbox and the query no `in:`: one request rather
    /// than one per configured folder, and a folder the account does not
    /// configure (an Archive subfolder) is searched too.
    EveryFolder,
}

/// One validated `message.search_server`.
struct SearchRequest {
    account: AccountConfig,
    /// What the user typed, kept verbatim for the settle.
    query: String,
    parsed: crate::search::Query,
    targets: Targets,
    /// Every folder a hit found across every folder may come from, as
    /// `(label, folder id or server name)`: the sidebar's under their labels,
    /// the ignored ones under their server names ([`hit_labels`]).
    configured: Vec<(String, String)>,
    /// The store key of each folder a hit found across every folder is
    /// listed under, by that label ([`hit_keys`]), which is what the hit's
    /// row is looked up in.
    hit_keys: std::collections::HashMap<String, String>,
    /// The number of hits the whole search answers with (PERSO-175).
    limit: usize,
    /// The order the hits are cut in and listed in (PERSO-273).
    order: SearchOrder,
    /// The normalised Message-IDs the local pass is already showing.
    excluded: HashSet<String>,
    secrets: crate::secrets::SecretsBackendKind,
}

/// Validate one server search.
///
/// `query` is the grammar a user types rather than an engine enum: the overlay
/// holds a parsed `search::Query` and renders it back with
/// `search::to_query_string`, so one parser serves every backend, which is
/// `LST-06`'s whole point. The field filters `mp mail search` takes as flags travel
/// under `message.search`'s names and build the same query.
fn search_request(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<SearchRequest, RpcError> {
    let mut known = vec![
        "account",
        "query",
        "mailboxes",
        "limit",
        "order",
        "exclude_message_ids",
    ];
    known.extend(super::message::SEARCH_FLAG_PARAMS);
    only_params("message.search_server", params, &known)?;
    let name = string_param(params, "account")?;
    let account = super::sync::syncable_account(&snapshot.accounts, &name)?;
    let query = string_param(params, "query")?;
    let parsed = crate::search::from_cli(&query, &super::message::search_flags(params)?)
        .map_err(invalid_params)?;

    // The sidebar's folders (#0141). A search that names no mailbox runs over
    // the `sync` ones, the received mail; a `status-only` folder is searched
    // when it is named, since a Proton label repeats a real folder's messages
    // and the trash holds what the user threw away.
    let catalogue = crate::catalogue::Catalogue::load(account);
    let rows = crate::catalogue::sidebar(account, &catalogue);
    let searchable = |default_only: bool| -> Vec<SearchTarget> {
        rows.iter()
            .filter(|row| !default_only || row.policy == crate::config::FolderPolicy::Sync)
            .filter_map(|row| {
                row.server.clone().map(|server_name| SearchTarget {
                    slug: row.slug.clone(),
                    label: row.label.clone(),
                    server_name,
                    folder_id: catalogue
                        .folders
                        .iter()
                        .find(|f| f.key == row.slug && !f.missing)
                        .and_then(|f| f.id.clone()),
                })
            })
            .collect()
    };
    let configured = searchable(false);
    let default_targets = searchable(true);
    let targets = search_targets(
        params.get("mailboxes"),
        parsed.in_mailbox.as_deref(),
        account.auth_method == AuthMethod::Graph,
        &configured,
        &default_targets,
        &server_delimiters(&catalogue),
    )?;

    let limit = match params.get("limit") {
        None | Some(Value::Null) => DEFAULT_SEARCH_LIMIT,
        Some(value) => value
            .as_u64()
            .and_then(|limit| usize::try_from(limit).ok())
            .ok_or_else(|| invalid_params("limit is a non-negative integer"))?,
    };
    let order = super::message::search_order(params)?;
    let excluded = match params.get("exclude_message_ids") {
        None | Some(Value::Null) => HashSet::new(),
        Some(Value::Array(ids)) => ids
            .iter()
            .map(|id| {
                id.as_str()
                    .map(read::normalize_message_id_key)
                    .ok_or_else(|| {
                        invalid_params("exclude_message_ids is an array of Message-ID strings")
                    })
            })
            .collect::<Result<HashSet<String>, RpcError>>()?,
        Some(_) => {
            return Err(invalid_params(
                "exclude_message_ids is an array of Message-ID strings",
            ))
        }
    };

    Ok(SearchRequest {
        account: account.clone(),
        query,
        parsed,
        targets,
        configured: hit_labels(&catalogue, &configured),
        hit_keys: hit_keys(&catalogue, &configured),
        limit,
        order,
        excluded,
        secrets: snapshot.config.secrets_backend,
    })
}

/// What a hit of a search across every folder is listed under, per folder:
/// a sidebar mailbox under its label, any other folder the listing holds
/// (an ignored one, such as an Exchange child folder an override drops)
/// under its server name, which is what [`fetch_storage`] finds it by. Each
/// is keyed by its Graph folder id when the listing has one, so labelling a
/// hit costs no request ([`crate::graph::GraphClient::folder_labels`]).
fn hit_labels(
    catalogue: &crate::catalogue::Catalogue,
    sidebar: &[SearchTarget],
) -> Vec<(String, String)> {
    let mut labels: Vec<(String, String)> = sidebar
        .iter()
        .map(|target| {
            (
                target.label.clone(),
                target
                    .folder_id
                    .clone()
                    .unwrap_or_else(|| target.server_name.clone()),
            )
        })
        .collect();
    labels.extend(
        catalogue
            .folders
            .iter()
            .filter(|f| !f.listed() && !f.missing)
            .filter_map(|f| {
                let id = f.id.clone()?;
                Some((f.listed_as.clone().unwrap_or_else(|| f.server.clone()), id))
            }),
    );
    labels
}

/// The store key behind each label [`hit_labels`] lists a folder under: a
/// sidebar mailbox's slug under its label, any other folder's key under its
/// server name.
///
/// A label is the sidebar's (`Sent`) and a row's mailbox is the store's key
/// (`sent`), so a hit is matched to the copy in its own folder by this key,
/// never by the label it is listed under.
fn hit_keys(
    catalogue: &crate::catalogue::Catalogue,
    sidebar: &[SearchTarget],
) -> std::collections::HashMap<String, String> {
    let mut keys: std::collections::HashMap<String, String> = catalogue
        .folders
        .iter()
        .filter(|f| !f.listed() && !f.missing)
        .map(|f| {
            let label = f.listed_as.clone().unwrap_or_else(|| f.server.clone());
            (label, f.key.clone())
        })
        .collect();
    keys.extend(
        sidebar
            .iter()
            .map(|target| (target.label.clone(), target.slug.clone())),
    );
    keys
}

/// What a search runs against, from its `mailboxes` param, the query's own
/// `in:` directive, and whether the account is on Graph.
///
/// `mailboxes` first, then `in:`, which is the precedence `mp mail search` gives
/// `--mailbox` over `in:`. Naming neither searches every `sync` folder
/// on IMAP, which has no query across mailboxes, and every folder at once on
/// Graph (PERSO-175).
fn search_targets(
    mailboxes: Option<&Value>,
    in_mailbox: Option<&str>,
    graph: bool,
    configured: &[SearchTarget],
    default_targets: &[SearchTarget],
    delimiters: &[String],
) -> Result<Targets, RpcError> {
    match mailboxes {
        None | Some(Value::Null) => Ok(match in_mailbox {
            Some(wanted) => Targets::Mailboxes(vec![pick_target(configured, wanted, delimiters)?]),
            None if graph => Targets::EveryFolder,
            None => Targets::Mailboxes(default_targets.to_vec()),
        }),
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| {
                let wanted = name
                    .as_str()
                    .ok_or_else(|| invalid_params("mailboxes is an array of mailbox names"))?;
                pick_target(configured, wanted, delimiters)
            })
            .collect::<Result<Vec<SearchTarget>, RpcError>>()
            .map(Targets::Mailboxes),
        Some(_) => Err(invalid_params(
            "mailboxes is an array of mailbox names, or null for every searchable one",
        )),
    }
}

/// The target `wanted` names.
///
/// A sidebar mailbox by its store key, its label or its server name, in that
/// order ([`mp_protocol::state::pick_mailbox`], as
/// [`super::message::resolve_mailbox`] matches): the overlay holds a target of
/// `(label, server_name)` and the search grammar's `in:` directive is matched
/// against both, so the wire takes whichever the caller has in hand rather
/// than making it re-derive the other.
///
/// Any other name is a folder on the server, searched under its own name
/// (Sylvain, 2026-10-22): the rule mailbox discovery (#0141) brings, where
/// every folder the server lists is a mailbox. A name the server does not
/// list fails that one mailbox, as a refused SELECT, and lands in the settle's
/// `unreachable`; it does not fail the call. The notes folder is refused
/// (PERSO-373), at the top level or under any of `delimiters`, the ones the
/// server lists its folders with.
fn pick_target(
    configured: &[SearchTarget],
    wanted: &str,
    delimiters: &[String],
) -> Result<SearchTarget, RpcError> {
    if wanted.trim().is_empty() {
        return Err(invalid_params("a mailbox name is not empty"));
    }
    let notes = |delimiter: &String| crate::notes_sync::is_notes_folder(wanted, Some(delimiter));
    if wanted == crate::notes_sync::FOLDER || delimiters.iter().any(notes) {
        return Err(invalid_params(
            "the notes folder holds the notes sync's messages and is not searched",
        ));
    }
    Ok(
        mp_protocol::state::pick_mailbox(configured, wanted, SearchTarget::names)
            .cloned()
            .unwrap_or_else(|| SearchTarget {
                slug: wanted.to_string(),
                label: wanted.to_string(),
                server_name: wanted.to_string(),
                folder_id: None,
            }),
    )
}

/// The hierarchy delimiters `catalogue`'s server listed its folders with,
/// `/` when it listed none, which is what the catalogue reads a name by.
fn server_delimiters(catalogue: &crate::catalogue::Catalogue) -> Vec<String> {
    let mut delimiters: Vec<String> = catalogue
        .folders
        .iter()
        .filter_map(|folder| folder.delimiter.clone())
        .filter(|delimiter| !delimiter.is_empty())
        .collect();
    delimiters.sort();
    delimiters.dedup();
    if delimiters.is_empty() {
        delimiters.push("/".to_string());
    }
    delimiters
}

/// One server search, from the credential resolution to the settle.
async fn run_search(
    request: SearchRequest,
    handle: OperationHandle,
    canonical: Arc<CanonicalState>,
) {
    handle.set_running();
    let name = request.account.name.clone();
    if let Err(e) = super::open_secrets(&name, request.secrets) {
        return handle.fail(DomainError::from(e));
    }
    let graph = request.account.auth_method == AuthMethod::Graph;
    let outcome = if graph {
        search_graph(&request, &handle, &canonical).await
    } else {
        search_imap(&request, &handle, &canonical).await
    };
    match outcome {
        Ok(settled) => match serde_json::to_value(&settled) {
            Ok(settled) => handle.succeed(settled),
            Err(e) => handle.fail(DomainError::from(internal(format!("{e:#}")))),
        },
        Err(e) => handle.fail(DomainError::from(super::server_error(&name, &e))),
    }
}

/// The scopes of the request's targets, in search order.
fn scopes(request: &SearchRequest) -> Vec<Scope> {
    match &request.targets {
        Targets::Mailboxes(targets) => targets
            .iter()
            .map(|target| {
                Scope::Mailbox(
                    target
                        .folder_id
                        .clone()
                        .unwrap_or_else(|| target.server_name.clone()),
                )
            })
            .collect(),
        Targets::EveryFolder => vec![Scope::EveryFolder],
    }
}

/// The store key of the folder the `index`-th scope's hits sit in: the
/// target's own, or, for a hit found across every folder, the key of the
/// folder it is listed under as `folder`.
fn target_key<'r>(
    request: &'r SearchRequest,
    index: usize,
    folder: Option<&str>,
) -> Option<&'r str> {
    match (folder, &request.targets) {
        (Some(label), _) => request.hit_keys.get(label).map(String::as_str),
        (None, Targets::Mailboxes(targets)) => Some(targets[index].slug.as_str()),
        (None, Targets::EveryFolder) => None,
    }
}

/// The label the `index`-th scope of the request is reported under.
fn target_label(request: &SearchRequest, index: usize) -> &str {
    match &request.targets {
        Targets::Mailboxes(targets) => &targets[index].label,
        Targets::EveryFolder => EVERY_FOLDER_LABEL,
    }
}

/// Why a Proton Mail Bridge mailbox was searched in the local store, the
/// sentence the settle's `local_mailboxes` carries (PERSO-324).
const PROTON_HEADERS: &str = "Proton Mail Bridge misses non-ASCII words in encoded headers";

/// The plain-IMAP leg: one session, both passes on it.
async fn search_imap(
    request: &SearchRequest,
    handle: &OperationHandle,
    canonical: &CanonicalState,
) -> anyhow::Result<ServerSearchSettled> {
    // One grammar (#0086a): the caller already parsed to the shared AST, so
    // this renders it for *this* server. Gmail runs has:attachment through
    // X-GM-RAW; a plain server has no attachment key, so the residue is
    // post-filtered against the store, and the settle names it in
    // `local_terms` (PERSO-131) as `mp mail search --json` does (PERSO-122).
    let imap = crate::config::ImapConfig::load(&request.account)?;
    let gmail = crate::imap_client::is_gmail(&imap);
    let (imap_search, attachment_postfilter, local_terms) = imap_lowering(&request.parsed, gmail)?;
    let mut stream = Stream::new(
        request,
        handle,
        canonical,
        attachment_postfilter,
        local_terms,
    );

    let mut session = crate::imap_client::open_imap_session(&imap).await?;
    // Proton Mail Bridge takes a non-ASCII search and misses the word in an
    // RFC 2047-encoded header, so such a query is the store's to answer
    // (PERSO-324).
    let store_first = (session.get_ref().is_proton_bridge()
        && request.parsed.has_non_ascii_header_term())
    .then(|| PROTON_HEADERS.to_string());
    // A mailbox the server cannot search for its charset is searched in the
    // store instead (PERSO-214).
    let mut backend = StoreFallback {
        inner: ImapSearch {
            session: &mut session,
            search: imap_search,
            message_id: request.parsed.message_id.clone(),
        },
        account: &request.account.name,
        account_dir: crate::config::account_dir(&request.account.name),
        query: &request.parsed,
        mailboxes: store_keys(&request.targets),
        store_first,
    };
    let cut = two_phase(
        &mut backend,
        &scopes(request),
        request.limit,
        request.order,
        &mut stream,
    )
    .await;
    session.logout().await.ok();
    stream.settle(cut)
}

/// The store key of each target mailbox, by the server name its scope
/// carries, which is what the store searches a mailbox the server cannot
/// search by.
fn store_keys(targets: &Targets) -> std::collections::HashMap<String, String> {
    match targets {
        Targets::Mailboxes(targets) => targets
            .iter()
            .map(|target| (target.server_name.clone(), target.slug.clone()))
            .collect(),
        Targets::EveryFolder => Default::default(),
    }
}

/// The SEARCH command one IMAP server runs for `parsed`, whether the hits
/// must be post-filtered against the store's attachment index, and the terms
/// that post-filter answers, which is the settle's `local_terms`.
///
/// Gmail runs every term through `X-GM-RAW`, and a plain server has no
/// attachment key.
fn imap_lowering(
    parsed: &crate::search::Query,
    gmail: bool,
) -> anyhow::Result<(String, bool, Vec<String>)> {
    if gmail {
        let search =
            crate::search::to_gmail_search_command(parsed).map_err(|e| anyhow::anyhow!("{e}"))?;
        return Ok((search, false, Vec::new()));
    }
    let lowered = crate::search::to_imap(parsed).map_err(|e| anyhow::anyhow!("{e}"))?;
    let local_terms = lowered.local_terms();
    Ok((lowered.search, lowered.attachment_postfilter, local_terms))
}

/// `local` when the store answered any term, `server` otherwise.
fn coverage_of(local_terms: &[String]) -> SearchCoverage {
    if local_terms.is_empty() {
        SearchCoverage::Server
    } else {
        SearchCoverage::Local
    }
}

/// The Graph leg, which searches the named folders one at a time, or every
/// folder in one query when none is named, over HTTP.
async fn search_graph(
    request: &SearchRequest,
    handle: &OperationHandle,
    canonical: &CanonicalState,
) -> anyhow::Result<ServerSearchSettled> {
    let config = crate::config::GraphConfig::load(&request.account)?;
    let client = crate::graph::GraphClient::new_async(&config).await?;
    let mut stream = Stream::new(request, handle, canonical, false, Vec::new());
    let mut backend = GraphSearch::new(&client, &request.parsed, &request.configured);
    let cut = two_phase(
        &mut backend,
        &scopes(request),
        request.limit,
        request.order,
        &mut stream,
    )
    .await;
    stream.settle(cut)
}

/// What a running search has dropped and published so far.
///
/// One type for both legs because the difference between them is the backend
/// that answers the two passes and nothing else: the dedup, the attachment
/// post-filter, the store resolution and the event are the same fact either
/// way.
struct Stream<'a> {
    request: &'a SearchRequest,
    handle: &'a OperationHandle,
    canonical: &'a CanonicalState,
    /// The normalised Message-IDs the store marks as carrying an attachment,
    /// when a plain-IMAP `has:attachment` residue is post-filtered against
    /// the store (#0086a option b). `None` when nothing is post-filtered.
    with_attachments: Option<HashSet<String>>,
    /// The terms the store answered rather than the server, which the settle
    /// reports so a client can say un-synced mail is not covered (PERSO-131).
    local_terms: Vec<String>,
    /// The mailboxes the store searched in the server's stead, with why
    /// (PERSO-214).
    local_mailboxes: Vec<LocalMailbox>,
    /// The `date_sort` of each hit published, indexed by its `seq`, which
    /// the settle's `hit_order` is sorted by.
    published: Vec<String>,
    /// Hits the local pass was already showing.
    deduplicated: usize,
    /// One `{mailbox, error}` per mailbox that refused.
    unreachable: Vec<UnreachableMailbox>,
    /// The index of every scope that refused, its search or its download.
    refused_scopes: HashSet<usize>,
    /// Message-IDs this search has already admitted, so two mailboxes holding
    /// one message report it once.
    seen: HashSet<String>,
}

impl<'a> Stream<'a> {
    /// A stream for `request`, reading the store's attachment index once
    /// when the post-filter needs it.
    ///
    /// [`crate::store::open_store`] and never [`Store::open`]: this method's
    /// gate is [`super::sync::syncable_account`], which admits an account that
    /// has never synced, and `Store::open` *creates* the file it is handed. A
    /// search against such an account would therefore hand it an empty store,
    /// after which [`super::account::state_of_path`] reports it `ready` and
    /// every read method answers an empty listing where `-32006` is owed. An
    /// account with no store has no hit carrying an attachment, which is the
    /// truth: un-synced mail is what `local_terms` says is not covered.
    fn new(
        request: &'a SearchRequest,
        handle: &'a OperationHandle,
        canonical: &'a CanonicalState,
        attachment_postfilter: bool,
        local_terms: Vec<String>,
    ) -> Stream<'a> {
        let account = &request.account.name;
        let with_attachments = attachment_postfilter.then(|| {
            let Some(store) = crate::store::open_store(account) else {
                return HashSet::new();
            };
            read::message_ids_with_attachments(&store, account).unwrap_or_else(|e| {
                log::warn!("[search_server] reading the attachment index of {account}: {e:#}");
                HashSet::new()
            })
        });
        Stream {
            request,
            handle,
            canonical,
            with_attachments,
            local_terms,
            local_mailboxes: Vec::new(),
            published: Vec::new(),
            deduplicated: 0,
            unreachable: Vec::new(),
            refused_scopes: HashSet::new(),
            seen: HashSet::new(),
        }
    }

    /// What the operation settles with, or the error it fails with when
    /// every mailbox refused and none was answered (PERSO-214).
    ///
    /// A refused mailbox does not fail the search while another answered,
    /// even with nothing: four folders of answers are worth having. When
    /// every one refused and the store stood in for none, there is no answer
    /// at all, and settling with zero hits read as "No results found".
    fn settle(self, cut: Cut) -> anyhow::Result<ServerSearchSettled> {
        let scopes = scopes(self.request).len();
        if scopes > 0
            && self.refused_scopes.len() >= scopes
            && self.published.is_empty()
            && self.local_mailboxes.is_empty()
        {
            anyhow::bail!("{}", every_mailbox_failed(&self.unreachable));
        }
        let coverage = if self.local_mailboxes.is_empty() {
            coverage_of(&self.local_terms)
        } else {
            SearchCoverage::Local
        };
        let order = self.request.order.on_server();
        Ok(ServerSearchSettled {
            account: self.request.account.name.clone(),
            query: self.request.query.clone(),
            hits: self.published.len() as u64,
            deduplicated: self.deduplicated as u64,
            unreachable: self.unreachable,
            coverage,
            local_terms: self.local_terms,
            local_mailboxes: self.local_mailboxes,
            truncated: cut.truncated,
            capped: cut.capped,
            order,
            hit_order: hit_order(&self.published, order),
        })
    }
}

/// The error of a search every mailbox refused (PERSO-214): the mailboxes and
/// the reason, once when they share it, as a server refusing every folder
/// for one cause does, else each mailbox with its own.
fn every_mailbox_failed(unreachable: &[UnreachableMailbox]) -> String {
    let first = unreachable.first().map(|refused| refused.error.as_str());
    if unreachable
        .iter()
        .all(|refused| Some(refused.error.as_str()) == first)
    {
        let mailboxes: Vec<&str> = unreachable
            .iter()
            .map(|refused| refused.mailbox.as_str())
            .collect();
        return format!(
            "The server search failed in every mailbox ({}): {}",
            mailboxes.join(", "),
            first.unwrap_or("no reason given")
        );
    }
    let each: Vec<String> = unreachable
        .iter()
        .map(|refused| format!("{}: {}", refused.mailbox, refused.error))
        .collect();
    format!(
        "The server search failed in every mailbox: {}",
        each.join("; ")
    )
}

/// The `seq` of every published hit, `date_sort` keys indexed by `seq`, in
/// `order` by date, an unknown date (an empty key) last, the stream's order
/// among equals: [`SearchOrder::by_date_sort`], the comparator both clients
/// merge the two passes with.
fn hit_order(date_sorts: &[String], order: SearchOrder) -> Vec<u64> {
    let mut seqs: Vec<usize> = (0..date_sorts.len()).collect();
    // Stable, so equal dates keep the order they streamed in.
    seqs.sort_by(|a, b| order.by_date_sort(&date_sorts[*a], &date_sorts[*b]));
    seqs.into_iter().map(|seq| seq as u64).collect()
}

impl SearchSink for Stream<'_> {
    /// The attachment post-filter, the local pass's exclusions and the
    /// cross-mailbox dedup, all on the first pass, so a hit any of them drops
    /// neither takes a place under the limit nor is downloaded.
    fn admit(&mut self, message_id: Option<&str>) -> bool {
        match admission(
            message_id,
            self.with_attachments.as_ref(),
            &self.request.excluded,
            &mut self.seen,
        ) {
            Admission::Admitted => true,
            Admission::Excluded => {
                self.deduplicated += 1;
                false
            }
            Admission::NoAttachment | Admission::Duplicate => false,
        }
    }

    /// One mailbox's downloaded hits: resolve against the store and publish.
    ///
    /// The store is opened and dropped inside this call and never held across
    /// an `.await`, which is what keeps the search future `Send`; it is
    /// optional for the reason [`Stream::new`] gives, and `to_hit` takes a
    /// `None` store as "the local store knows nothing about this hit".
    fn land(&mut self, mailbox: usize, folder: Option<&str>, emails: Vec<FetchedEmail>) {
        let label = folder.unwrap_or_else(|| target_label(self.request, mailbox));
        let key = target_key(self.request, mailbox, folder);
        log::info!("[search_server] '{label}' landed {} hit(s)", emails.len());
        let account = &self.request.account.name;
        let store = crate::store::open_store(account);
        for email in emails {
            let hit = to_hit(store.as_ref(), account, label, key, &email);
            let date_sort = hit.date_sort.clone();
            let event = ServerSearchHitEvent {
                operation_id: self.handle.id().as_str().to_string(),
                seq: self.published.len() as u64,
                hit,
            };
            self.canonical.publish(Event::Lifecycle {
                kind: KIND_SERVER_SEARCH_HIT,
                payload: json!(event),
            });
            self.published.push(date_sort);
        }
    }

    /// One mailbox the server refused, which does not fail the search.
    fn refused(&mut self, mailbox: usize, error: &anyhow::Error) {
        let label = target_label(self.request, mailbox);
        log::warn!("[search_server] search in {label} failed: {error}");
        self.refused_scopes.insert(mailbox);
        self.unreachable.push(UnreachableMailbox {
            mailbox: label.to_string(),
            error: format!("{error}"),
        });
    }

    /// One mailbox the store searched in the server's stead (PERSO-214).
    fn answered_locally(&mut self, mailbox: usize, reason: &str) {
        let label = target_label(self.request, mailbox);
        log::info!("[search_server] '{label}' searched in the local store: {reason}");
        self.local_mailboxes.push(LocalMailbox {
            mailbox: label.to_string(),
            reason: reason.to_string(),
        });
    }
}

/// What the first pass does with one hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    /// It competes for the limit.
    Admitted,
    /// The store marks no attachment on it, under a plain-IMAP
    /// `has:attachment`; a hit without a Message-ID has no mark to read.
    NoAttachment,
    /// The local pass is already showing it, which the settle counts.
    Excluded,
    /// Another mailbox already admitted it.
    Duplicate,
}

/// The [`Admission`] of a hit carrying `message_id`, recording it in `seen`
/// when admitted.
///
/// Plain-IMAP `has:attachment` (#0086a option b) keeps only hits the local
/// store marks as carrying an attachment, `with_attachments` being that set;
/// the exclusions and the dedup are by normalised Message-ID, so a hit
/// without one is never a duplicate.
fn admission(
    message_id: Option<&str>,
    with_attachments: Option<&HashSet<String>>,
    excluded: &HashSet<String>,
    seen: &mut HashSet<String>,
) -> Admission {
    let key = message_id.map(read::normalize_message_id_key);
    if let Some(with_attachments) = with_attachments {
        if !key
            .as_ref()
            .is_some_and(|key| with_attachments.contains(key))
        {
            return Admission::NoAttachment;
        }
    }
    let Some(key) = key else {
        return Admission::Admitted;
    };
    if excluded.contains(&key) {
        Admission::Excluded
    } else if seen.insert(key) {
        Admission::Admitted
    } else {
        Admission::Duplicate
    }
}

/// One fetched message as the hit the overlay renders.
///
/// `row_id` and `selector` are the daemon's own resolution of the hit against
/// the account's store, by `Message-ID`: a hit that resolves is a row the
/// overlay can act on, and one that does not says so with `null` rather than
/// with an empty string, because "not in the store" is the fact every
/// row-dependent key of the overlay branches on.
///
/// `body_text` is the body as a reader sees it
/// ([`mp_core::body::for_reading`], PERSO-291): every client renders a hit
/// out of it, and the 300-character preview of `mp mail search` and a reply to a
/// server-only hit are cut from it.
///
/// `label` is the mailbox the hit is listed under, the sidebar's label, and
/// `key` the store key of that mailbox, which the hit's row is looked up in:
/// the copy in the mailbox it was found in. A mailbox whose key is unknown
/// or holds no copy falls back to a stored copy, which is still the message.
fn to_hit(
    store: Option<&Store>,
    account: &str,
    label: &str,
    key: Option<&str>,
    email: &FetchedEmail,
) -> ServerSearchHit {
    // Every row of the Message-ID, so the twins of the one the hit resolves
    // to are among them (PERSO-244).
    let row =
        store.zip(email.message_id.as_deref()).and_then(
            |(store, id)| match read::find_by_message_id(store, account, id) {
                Ok(mut rows) => {
                    let twins = crate::selector::Twins::among(&rows);
                    let hit = rows
                        .iter()
                        .position(|row| Some(row.mailbox.as_str()) == key)
                        .unwrap_or(0);
                    (!rows.is_empty()).then(|| {
                        let row = rows.swap_remove(hit);
                        let selector = Selector::for_listed(account, &row, &twins).to_string();
                        (row, selector)
                    })
                }
                Err(e) => {
                    log::warn!("[search_server] resolving {id} in {account}: {e:#}");
                    None
                }
            },
        );
    let (_display, date_sort) = resolve_date(
        &Some(email.date.clone()).filter(|date| !date.is_empty()),
        &None,
        std::path::Path::new(""),
    );
    ServerSearchHit {
        account: account.to_string(),
        mailbox: label.to_string(),
        message_id: email.message_id.clone(),
        row_id: row.as_ref().map(|(row, _)| row.id),
        selector: row.map(|(_, selector)| selector),
        from: email.from.clone(),
        to: email.to.clone(),
        cc: email.cc.clone(),
        reply_to: email.reply_to.clone(),
        bcc: email.bcc.clone(),
        subject: email.subject.clone(),
        date_display: email.date.clone(),
        date_sort,
        flags: MessageFlags {
            seen: email.flags.seen,
            answered: email.flags.answered,
            forwarded: email.flags.forwarded,
            flagged: email.flags.flagged,
        },
        has_attachments: email.has_attachments,
        is_invite: email.event.is_some(),
        body_text: mp_core::body::for_reading(&email.body_text),
        html_body: email.html_body.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain IMAP server answers `has:attachment` from the store and the
    /// settle says so; Gmail answers it itself (PERSO-131).
    #[test]
    fn a_plain_imap_attachment_term_is_reported_as_local() {
        let parsed = crate::search::from_cli(
            "from:borrmann has:attachment",
            &crate::search::Flags::default(),
        )
        .expect("the query parses");

        let (_, postfilter, local_terms) = imap_lowering(&parsed, false).expect("plain IMAP");
        assert!(postfilter);
        assert_eq!(local_terms, vec!["has:attachment".to_string()]);
        assert_eq!(coverage_of(&local_terms), SearchCoverage::Local);

        let (_, postfilter, local_terms) = imap_lowering(&parsed, true).expect("Gmail");
        assert!(!postfilter);
        assert!(local_terms.is_empty());
        assert_eq!(coverage_of(&local_terms), SearchCoverage::Server);

        let plain = crate::search::from_cli("from:borrmann", &crate::search::Flags::default())
            .expect("the query parses");
        let (_, _, local_terms) = imap_lowering(&plain, false).expect("plain IMAP");
        assert_eq!(coverage_of(&local_terms), SearchCoverage::Server);
    }

    /// A search every mailbox refused fails with the mailboxes and the reason
    /// once when they share it, as a server refusing every folder does, and
    /// each mailbox with its own otherwise (PERSO-214).
    #[test]
    fn a_search_every_mailbox_refused_names_where_and_why() {
        let refused = |mailbox: &str, error: &str| UnreachableMailbox {
            mailbox: mailbox.to_string(),
            error: error.to_string(),
        };
        assert_eq!(
            every_mailbox_failed(&[
                refused("Inbox", "IMAP search failed: the server answered NO: down"),
                refused("Sent", "IMAP search failed: the server answered NO: down"),
            ]),
            "The server search failed in every mailbox (Inbox, Sent): IMAP search failed: \
             the server answered NO: down"
        );
        assert_eq!(
            every_mailbox_failed(&[
                refused("Inbox", "timeout"),
                refused(
                    "Spesen",
                    "Failed to select mailbox 'Spesen': NO no such mailbox"
                ),
            ]),
            "The server search failed in every mailbox: Inbox: timeout; Spesen: Failed to \
             select mailbox 'Spesen': NO no such mailbox"
        );
    }

    /// A target is named by its label or by its server name, and any other
    /// name is a folder on the server, searched under that name (PERSO-175):
    /// `mp mail search --mailbox Spesen` reaches a folder the account does not
    /// configure. Only an empty name and the notes folder (PERSO-373), at
    /// any depth under the server's own delimiter, are refused.
    #[test]
    fn a_target_is_a_configured_mailbox_or_any_server_folder() {
        let slash = ["/".to_string()];
        let configured = vec![
            SearchTarget {
                slug: "inbox".to_string(),
                label: "Inbox".to_string(),
                server_name: "INBOX".to_string(),
                folder_id: None,
            },
            SearchTarget {
                slug: "Team/Reports".to_string(),
                label: "Extra".to_string(),
                server_name: "Team/Reports".to_string(),
                folder_id: None,
            },
        ];
        assert_eq!(
            pick_target(&configured, "inbox", &slash)
                .unwrap()
                .server_name,
            "INBOX"
        );
        assert_eq!(
            pick_target(&configured, "Team/Reports", &slash)
                .unwrap()
                .label,
            "Extra"
        );
        assert_eq!(
            pick_target(&configured, "Spesen", &slash).unwrap(),
            SearchTarget {
                slug: "Spesen".to_string(),
                label: "Spesen".to_string(),
                server_name: "Spesen".to_string(),
                folder_id: None,
            }
        );
        let refused = pick_target(&configured, " ", &slash).expect_err("an empty name");
        assert_eq!(refused.code, -32602);
        for (notes, delimiter) in [
            ("Mailypoppins Notes", "/"),
            ("Folders/Mailypoppins Notes", "/"),
            ("INBOX.Mailypoppins Notes", "."),
            ("Archive\\Mailypoppins Notes", "\\"),
        ] {
            let refused =
                pick_target(&configured, notes, &[delimiter.to_string()]).expect_err(notes);
            assert_eq!(refused.code, -32602, "{notes}");
            assert!(refused.message.contains("notes"), "{}", refused.message);
        }
        assert_eq!(
            pick_target(&configured, "Team.Mailypoppins Notes", &slash)
                .unwrap()
                .server_name,
            "Team.Mailypoppins Notes",
            "a `.` names no hierarchy on a server whose delimiter is `/`"
        );
    }

    /// #0141 follow-up: a hit across every folder is labelled from the
    /// listing's folder ids, the ignored folders included under their server
    /// names, which is what `message.fetch` resolves a hit's mailbox by.
    #[test]
    fn every_listed_graph_folder_labels_its_hits_by_id() {
        use crate::catalogue::{Catalogue, ListedFolder};
        let account = AccountConfig {
            auth_method: AuthMethod::Graph,
            ..Default::default()
        };
        let with_id = |name: &str, id: &str, attributes: &[&str]| ListedFolder {
            id: Some(id.to_string()),
            ..ListedFolder::named(name).with_attributes(attributes)
        };
        let catalogue = Catalogue::resolve(
            &account,
            &[
                with_id("Posteingang", "ID-INBOX", &["\\Inbox"]),
                with_id("Calendar", "ID-CAL", &[]),
                with_id("Calendar/Birthdays", "ID-BDAY", &[]),
            ],
        );
        let sidebar = vec![SearchTarget {
            slug: "inbox".to_string(),
            label: "Inbox".to_string(),
            server_name: "Posteingang".to_string(),
            folder_id: Some("ID-INBOX".to_string()),
        }];
        let labels = hit_labels(&catalogue, &sidebar);
        assert_eq!(
            labels,
            vec![
                ("Inbox".to_string(), "ID-INBOX".to_string()),
                ("Calendar".to_string(), "ID-CAL".to_string()),
                ("Calendar/Birthdays".to_string(), "ID-BDAY".to_string()),
            ]
        );
        let (key, server) = fetch_storage(&account, &catalogue, "Calendar/Birthdays").unwrap();
        assert_eq!(
            (key.as_str(), server.as_str()),
            ("Calendar/Birthdays", "Calendar/Birthdays")
        );
    }

    /// #0141: a pinned extra called `Trash` is searched when it is named, not
    /// the folder the server marks `\Trash`, which the sidebar labels `Trash`
    /// and lists first.
    #[test]
    fn a_store_key_outranks_another_folders_label() {
        let configured = vec![
            SearchTarget {
                slug: "Deleted Items".to_string(),
                label: "Trash".to_string(),
                server_name: "Deleted Items".to_string(),
                folder_id: None,
            },
            SearchTarget {
                slug: "Trash".to_string(),
                label: "Trash".to_string(),
                server_name: "Trash".to_string(),
                folder_id: None,
            },
        ];
        assert_eq!(
            pick_target(&configured, "trash", &[]).unwrap().server_name,
            "Trash"
        );
        assert_eq!(
            pick_target(&configured, "deleted items", &[])
                .unwrap()
                .server_name,
            "Deleted Items"
        );
    }

    /// A search that names no mailbox and no `in:` runs across every folder
    /// in one query on Graph, which reaches a folder the account does not
    /// configure, and over the `sync` folders on IMAP, leaving a counts-only
    /// label or trash out (#0141); a named one is searched alone on either,
    /// counts-only included (PERSO-175).
    #[test]
    fn graph_searches_every_folder_at_once_when_no_mailbox_is_named() {
        let target = |name: &str| SearchTarget {
            slug: name.to_string(),
            label: name.to_string(),
            server_name: name.to_string(),
            folder_id: None,
        };
        let configured = vec![target("Inbox"), target("Archive"), target("Labels/AI")];
        let default_targets = configured[..2].to_vec();
        assert_eq!(
            search_targets(None, None, true, &configured, &default_targets, &[]).unwrap(),
            Targets::EveryFolder
        );
        assert_eq!(
            search_targets(
                Some(&Value::Null),
                None,
                false,
                &configured,
                &default_targets,
                &[]
            )
            .unwrap(),
            Targets::Mailboxes(default_targets.clone())
        );
        assert_eq!(
            search_targets(
                None,
                Some("archive"),
                true,
                &configured,
                &default_targets,
                &[]
            )
            .unwrap(),
            Targets::Mailboxes(vec![configured[1].clone()])
        );
        assert_eq!(
            search_targets(
                Some(&json!(["Inbox"])),
                None,
                true,
                &configured,
                &default_targets,
                &[]
            )
            .unwrap(),
            Targets::Mailboxes(vec![configured[0].clone()])
        );
        assert_eq!(
            search_targets(
                None,
                Some("labels/ai"),
                false,
                &configured,
                &default_targets,
                &[]
            )
            .unwrap(),
            Targets::Mailboxes(vec![configured[2].clone()])
        );
    }

    /// The first pass drops a hit the store marks no attachment on under a
    /// plain-IMAP `has:attachment`, one the local pass is showing, and the
    /// second copy of one another mailbox holds, before any of them takes a
    /// place under the limit (PERSO-175).
    #[test]
    fn the_first_pass_filters_before_the_limit_is_spent() {
        let key = |mid: &str| read::normalize_message_id_key(mid);
        let with_attachments: HashSet<String> =
            ["<pdf@x>", "<shown@x>"].into_iter().map(key).collect();
        let excluded: HashSet<String> = [key("<shown@x>")].into_iter().collect();
        let mut seen = HashSet::new();
        let mut admit = |mid: Option<&str>, attachments: bool| {
            admission(
                mid,
                attachments.then_some(&with_attachments),
                &excluded,
                &mut seen,
            )
        };

        assert_eq!(admit(Some("<pdf@x>"), true), Admission::Admitted);
        assert_eq!(admit(Some("<PDF@x>"), true), Admission::Duplicate);
        assert_eq!(admit(Some("<plain@x>"), true), Admission::NoAttachment);
        assert_eq!(admit(None, true), Admission::NoAttachment);
        assert_eq!(admit(Some("<shown@x>"), true), Admission::Excluded);
        assert_eq!(admit(Some("<plain@x>"), false), Admission::Admitted);
        assert_eq!(admit(None, false), Admission::Admitted);
    }

    fn email(mid: &str) -> FetchedEmail {
        FetchedEmail {
            from: "a@x".into(),
            to: "me@x".into(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: "Re: plan".into(),
            date: "Thu, 22 Oct 2026 10:00:00 +0000".into(),
            body_text: "body".into(),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some(mid.into()),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        }
    }

    /// Two copies of `<twice@x>` in `account`'s inbox, at UIDs 1 and 2.
    fn twins(store: &Store, blobs: &BlobStore, account: &str) {
        for uid in [1, 2] {
            crate::ingest::ingest_twin(
                store,
                blobs,
                &crate::ingest::IngestInput {
                    account,
                    mailbox: "inbox",
                    uid,
                    email: &email("<twice@x>"),
                    raw: None,
                },
            );
        }
    }

    /// PERSO-340: `message.fetch` of a message the store already holds
    /// answers the row it found by that copy's selector, UID included, when
    /// the copy's mailbox holds a second one; the bare selector names both.
    #[test]
    fn a_held_row_with_a_twin_is_answered_by_its_own_copy() {
        let _data = crate::config::test_env::TestDataDir::new();
        let store = Store::open(crate::config::store_path("acct")).unwrap();
        twins(&store, &BlobStore::for_account("acct"), "acct");
        let held = held_row("acct", "<twice@x>").unwrap().expect("held");
        let uid = held["uid"].as_i64().unwrap();
        assert_eq!(held["selector"], format!("mp://acct/inbox/twice@x/{uid}"));
    }

    /// PERSO-247: the held row is answered by its own copy's selector when
    /// its twin stores the `Message-ID` without angle brackets.
    #[test]
    fn a_held_row_beside_a_twin_stored_without_brackets_is_answered_by_its_own_copy() {
        let _data = crate::config::test_env::TestDataDir::new();
        let store = Store::open(crate::config::store_path("acct")).unwrap();
        twins(&store, &BlobStore::for_account("acct"), "acct");
        store
            .conn()
            .execute(
                "UPDATE messages SET message_id = 'twice@x' WHERE uid = 2",
                [],
            )
            .unwrap();
        let held = held_row("acct", "<twice@x>").unwrap().expect("held");
        assert_eq!(held["uid"], 1);
        assert_eq!(held["selector"], "mp://acct/inbox/twice@x/1");
    }

    /// PERSO-247: a fetch asking for the other bracketing of a stored
    /// `Message-ID` finds the held copy rather than fetching it again.
    #[test]
    fn a_held_row_is_found_by_the_other_bracketing() {
        let _data = crate::config::test_env::TestDataDir::new();
        let store = Store::open(crate::config::store_path("acct")).unwrap();
        crate::ingest::ingest_twin(
            &store,
            &BlobStore::for_account("acct"),
            &crate::ingest::IngestInput {
                account: "acct",
                mailbox: "inbox",
                uid: 1,
                email: &email("<twice@x>"),
                raw: None,
            },
        );
        let held = held_row("acct", "twice@x").unwrap().expect("held");
        assert_eq!(held["uid"], 1);
        assert_eq!(held["selector"], "mp://acct/inbox/twice@x");
    }

    /// PERSO-340: a fetch that lands on a copy whose mailbox holds a second
    /// one answers that copy's selector, UID included.
    #[test]
    fn an_ingest_beside_a_twin_answers_its_own_copy() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        twins(&store, &blobs, "acct");
        let (_, selector, _) = ingest_into(
            &store,
            &blobs,
            "acct",
            "inbox",
            2,
            &email("<twice@x>"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(selector, "mp://acct/inbox/twice@x/2");
    }

    /// PERSO-291: a hit carries its body as a reader sees it, so every
    /// client's preview pane and the 300-character preview of `mp mail search`
    /// open on the text rather than on the blank lines above it.
    #[test]
    fn a_hit_carries_its_body_without_the_blank_lines_above_it() {
        let mut fetched = email("<blank@x>");
        fetched.body_text = format!(
            "{} \r\nDear Sir,\r\n\r\n\r\n\r\nthanks.\r\n\r\n",
            "\r\n".repeat(314)
        );
        let hit = to_hit(None, "acct", "Inbox", Some("inbox"), &fetched);
        assert_eq!(hit.body_text, "Dear Sir,\r\n\r\nthanks.\r\n");

        let listed = crate::read_cmd::ListedMessage::from_server_hit("acct", None, &hit, false);
        assert_eq!(
            listed.preview.as_deref(),
            Some("Dear Sir,\r\n\r\nthanks.\r\n")
        );
    }

    /// A hit names the copy in the mailbox it was found in, by that
    /// mailbox's store key and never by the label it is listed under: a
    /// self-sent message stored in the inbox and in sent, hit in Sent,
    /// resolves to the sent row. A hit whose folder the store does not key
    /// still names a stored copy, which is still the message.
    #[test]
    fn a_hit_resolves_to_the_copy_in_its_own_mailbox() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let mid = "<self@x>";
        for (mailbox, uid) in [("inbox", 7), ("sent", 3)] {
            ingest_into(
                &store,
                &blobs,
                "acct",
                mailbox,
                uid,
                &email(mid),
                None,
                None,
            )
            .unwrap();
        }
        let row_in = |mailbox: &str| {
            read::find_by_message_id(&store, "acct", mid)
                .unwrap()
                .into_iter()
                .find(|row| row.mailbox == mailbox)
                .unwrap()
                .id
        };

        let hit = to_hit(Some(&store), "acct", "Sent", Some("sent"), &email(mid));
        assert_eq!(hit.mailbox, "Sent", "listed under its label");
        assert_eq!(hit.selector.as_deref(), Some("mp://acct/sent/self@x"));
        assert_eq!(hit.row_id, Some(row_in("sent")));

        let hit = to_hit(Some(&store), "acct", "Inbox", Some("inbox"), &email(mid));
        assert_eq!(hit.selector.as_deref(), Some("mp://acct/inbox/self@x"));
        assert_eq!(hit.row_id, Some(row_in("inbox")));

        let hit = to_hit(Some(&store), "acct", "Old/2019", None, &email(mid));
        assert!(hit.selector.is_some(), "{hit:?}");
    }

    /// The store key of a hit's folder: a named target's slug, and, across
    /// every folder, the key behind the label a sidebar mailbox or an
    /// ignored folder is listed under.
    #[test]
    fn a_hits_folder_is_matched_by_its_store_key() {
        let target = |slug: &str, label: &str| SearchTarget {
            slug: slug.to_string(),
            label: label.to_string(),
            server_name: label.to_string(),
            folder_id: None,
        };
        let sidebar = [target("inbox", "Inbox"), target("sent", "Sent")];
        let keys = hit_keys(&crate::catalogue::Catalogue::default(), &sidebar);
        assert_eq!(keys.get("Sent").map(String::as_str), Some("sent"));
        assert_eq!(keys.get("Inbox").map(String::as_str), Some("inbox"));
        assert_eq!(
            keys.get("sent"),
            None,
            "keyed by the label a hit is listed under"
        );
    }

    /// A Graph hit `message.fetch` lands joins its stored parent at ingest and
    /// reads as asked, so the next sync's re-thread has no reason to list the
    /// folder for it (PERSO-147).
    #[test]
    fn a_fetched_graph_hit_threads_onto_its_stored_parent() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let ingest_one = |mid: &str, threading: Option<&crate::ingest::ThreadHints>| {
            ingest_into(
                &store,
                &blobs,
                "acct",
                "Inbox",
                crate::ingest::graph_uid(mid),
                &email(mid),
                None,
                threading,
            )
            .unwrap()
            .0
            .row_id
        };
        let field = |row: i64, column: &str| -> Option<String> {
            store
                .conn()
                .query_row(
                    &format!("SELECT {column} FROM messages WHERE id = ?1"),
                    [row],
                    |r| r.get(0),
                )
                .unwrap()
        };

        let parent = ingest_one("<p@x>", None);
        let hit = ingest_one(
            "<r@x>",
            Some(&crate::ingest::ThreadHints {
                in_reply_to: Some("<p@x>".into()),
                references: Some("<p@x>".into()),
                conversation_id: Some("AAQkConv=".into()),
            }),
        );
        assert_eq!(field(hit, "thread_id"), field(parent, "thread_id"));
        assert_eq!(field(hit, "conversation_id").as_deref(), Some("AAQkConv="));
        assert!(
            !crate::ingest::rethread_candidates(&store, "acct", "Inbox")
                .unwrap()
                .iter()
                .any(|c| c.row_id == hit),
            "the fetched hit is not a re-thread candidate"
        );
    }

    /// `message.fetch` files a hit under the folder the catalogue names and
    /// selects that folder on the server, so a read pool that stayed busy is
    /// `-32603` before the operation starts, where the configured mailboxes
    /// alone would fetch from, and file under, a folder the server may not
    /// have.
    #[test]
    fn a_fetch_is_refused_while_the_pool_is_busy() {
        let _data = crate::config::test_env::TestDataDir::new();
        let fx = crate::reconcile::tests::fixture_in(&crate::config::account_dir("alice"));
        crate::daemon::methods::pooled::list_archives(&fx.store);
        let snapshot = super::super::super::config::Snapshot {
            revision: 0,
            state: super::super::super::config::ConfigState::Ok,
            config: Arc::new(crate::config::GlobalConfig::default()),
            accounts: Arc::new(vec![AccountConfig {
                name: "alice".to_string(),
                ..Default::default()
            }]),
        };
        let params = json!({"account": "alice", "mailbox": "archive", "message_id": "<m@x>"});
        let request = fetch_request(&params, &snapshot).expect("an idle pool");
        assert_eq!(request.server_name, "Archives");

        let _busy = crate::daemon::methods::pooled::busy(fx.store.path());
        let error = fetch_request(&params, &snapshot)
            .err()
            .expect("a busy pool is an error");
        assert_eq!(error.code, -32603, "{}", error.message);
        assert!(
            error.message.contains("stayed checked out"),
            "{}",
            error.message
        );
    }

    /// `message.fetch` waits for a busy read pool with its runtime worker
    /// handed on: the task beside it runs, and the fetch is refused before
    /// its operation starts.
    #[test]
    fn a_fetch_waits_for_a_busy_pool_off_the_runtime_thread() {
        use crate::daemon::methods::pooled;
        let (ran, answer) = pooled::while_busy(|| async {
            let method = MessageServerLeg {
                spec: MESSAGE_SERVER_LEG_METHOD_SPECS[0],
                config: pooled::config(vec![AccountConfig {
                    name: "alice".to_string(),
                    ..Default::default()
                }]),
                canonical: pooled::canonical(),
                operations: Arc::new(OperationRegistry::new()),
            };
            let params = json!({"account": "alice", "mailbox": "archive", "message_id": "<m@x>"});
            method
                .call(&pooled::ctx(), params, CancelToken::new())
                .await
                .map(|_| ())
        });
        assert!(
            ran,
            "message.fetch held the runtime's thread while it waited"
        );
        assert_eq!(answer.map_err(|e| e.code()), Err(-32603));
    }

    /// A server-search hit from any folder the server lists is fetchable
    /// through `message.fetch` (#0141): a folder the config never names, a
    /// counts-only label and an ignored union view are each stored under the
    /// folder's own key; a name the server does not list, and one that would
    /// land the row in a role's or the local Drafts' mailbox, are refused.
    /// Before the catalogue, every one of these but the Inbox was "not a
    /// mailbox of" the account.
    #[test]
    fn a_hit_from_any_server_folder_is_fetchable() {
        use crate::catalogue::{Catalogue, ListedFolder};
        let account = AccountConfig {
            name: "proton".to_string(),
            mailboxes: crate::config::MailboxesConfig {
                inbox: Some(crate::config::MailboxMapping {
                    server: "INBOX".to_string(),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let listed =
            |name: &str, attributes: &[&str]| ListedFolder::named(name).with_attributes(attributes);
        let catalogue = Catalogue::resolve(
            &account,
            &[
                listed("INBOX", &[]),
                listed("Folders", &["\\Noselect"]),
                listed("Labels", &["\\Noselect"]),
                listed("Projects", &[]),
                listed("Labels/AI", &[]),
                listed("All Mail", &["\\All"]),
                listed("Drafts", &["\\Drafts"]),
                listed("Sent", &["\\Sent"]),
                listed("sent", &[]),
            ],
        );
        let stored = |wanted: &str| fetch_storage(&account, &catalogue, wanted);
        let pair = |key: &str, server: &str| Ok((key.to_string(), server.to_string()));

        assert_eq!(stored("Inbox"), pair("inbox", "INBOX"));
        assert_eq!(
            stored("Projects"),
            pair("Projects", "Projects"),
            "never configured"
        );
        assert_eq!(
            stored("Labels/AI"),
            pair("Labels/AI", "Labels/AI"),
            "counts only"
        );
        assert_eq!(stored("All Mail"), pair("All Mail", "All Mail"), "ignored");
        assert_eq!(
            stored("Sent"),
            pair("sent", "Sent"),
            "the role's own folder"
        );
        for refused in ["Drafts", "sent", "Never Listed"] {
            let error = stored(refused).expect_err(refused);
            assert_eq!(error.code, -32602, "{refused}");
        }

        // The row lands under the folder's key, where its selector names it.
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let (key, _) = stored("Labels/AI").unwrap();
        let (row, selector, counts) = ingest_into(
            &store,
            &blobs,
            "proton",
            &key,
            7,
            &email("<l@x>"),
            None,
            None,
        )
        .unwrap();
        assert!(row.row_id > 0);
        assert_eq!(selector, "mp://proton/Labels%2FAI/l@x");
        assert!(matches!(
            counts,
            Some(Change::MailboxCounts { ref mailbox, total: 1, .. }) if mailbox == "Labels/AI"
        ));
    }

    /// The settle's `hit_order` lays the hits out by date in the order
    /// asked, an unknown date last and equal dates in stream order, whatever
    /// order the mailboxes streamed them in (PERSO-273).
    #[test]
    fn the_settle_orders_the_streamed_hits_by_date() {
        // Streamed mailbox by mailbox: an archive's hits, then the inbox's.
        let streamed: Vec<String> = [
            "2026-02-01T10:00:00",
            "",
            "2026-03-01T10:00:00",
            "2026-01-01T10:00:00",
            "2026-03-01T10:00:00",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(hit_order(&streamed, SearchOrder::Newest), [2, 4, 0, 3, 1]);
        assert_eq!(hit_order(&streamed, SearchOrder::Oldest), [3, 0, 2, 4, 1]);
        // A relevance search is answered newest first on the server.
        assert_eq!(
            hit_order(&streamed, SearchOrder::Relevance),
            [2, 4, 0, 3, 1]
        );
        assert!(hit_order(&[], SearchOrder::Newest).is_empty());

        // Several undated hits stay last, in stream order, in both orders.
        let undated: Vec<String> = ["", "2026-02-01T10:00:00", "", "2026-01-01T10:00:00"]
            .map(String::from)
            .to_vec();
        assert_eq!(hit_order(&undated, SearchOrder::Newest), [1, 3, 0, 2]);
        assert_eq!(hit_order(&undated, SearchOrder::Oldest), [3, 1, 0, 2]);
    }

    /// `order` is newest when absent or `null`, one of the three spellings
    /// otherwise, and anything else is a wrong parameter (PERSO-273).
    #[test]
    fn the_order_param_defaults_to_newest_and_refuses_an_unknown_one() {
        use super::super::message::search_order;
        assert_eq!(search_order(&json!({})).unwrap(), SearchOrder::Newest);
        assert_eq!(
            search_order(&json!({"order": null})).unwrap(),
            SearchOrder::Newest
        );
        assert_eq!(
            search_order(&json!({"order": "oldest"})).unwrap(),
            SearchOrder::Oldest
        );
        assert_eq!(
            search_order(&json!({"order": "relevance"})).unwrap(),
            SearchOrder::Relevance
        );
        for wrong in [json!("date"), json!(1)] {
            let refused = search_order(&json!({ "order": wrong })).unwrap_err();
            assert_eq!(refused.code, -32602, "invalid params");
        }
    }

    /// A state holding `account`, for the `list.patch` tests.
    fn patch_state(account: &str) -> Arc<CanonicalState> {
        use crate::daemon::state::{AccountSeed, InstanceId};
        Arc::new(CanonicalState::new(
            InstanceId::new("message-server"),
            vec![AccountSeed {
                name: account.to_string(),
                mailboxes: Vec::new(),
            }],
        ))
    }

    /// Each patch as `(mailbox, total, ops)`, an op as `(op, row id)`.
    type Patches = Vec<(String, u64, Vec<(&'static str, i64)>)>;

    /// Every `list.patch` `queue` holds, once `account`'s publisher is done.
    fn patches_of(
        state: &Arc<CanonicalState>,
        account: &str,
        queue: &mut crate::daemon::state::EventQueue,
    ) -> Patches {
        use mp_protocol::listing::ListPatchOp;
        crate::daemon::list_patch::flush(state, account);
        queue
            .drain_all()
            .into_iter()
            .filter_map(|(_, event)| match event {
                Event::Patch { payload } => {
                    let patch: mp_protocol::listing::ListPatch =
                        serde_json::from_value(payload).unwrap();
                    let ops = patch
                        .ops
                        .iter()
                        .map(|op| match op {
                            ListPatchOp::Insert { row } => ("insert", row.id),
                            ListPatchOp::Update { row } => ("update", row.id),
                            ListPatchOp::Remove { id, .. } => ("remove", *id),
                            ListPatchOp::Reset => ("reset", 0),
                            other => panic!("{other:?}"),
                        })
                        .collect();
                    Some((patch.mailbox, patch.total, ops))
                }
                _ => None,
            })
            .collect()
    }

    /// D3e: `message.fetch` publishes the row it lands to its mailbox as an
    /// `insert`, with the mailbox's total, and a fetch that rewrites the row
    /// the store held publishes an `update`; one that rewrites it unchanged
    /// publishes nothing (D3i).
    #[test]
    fn a_fetch_publishes_the_row_it_lands() {
        let _data = crate::config::test_env::TestDataDir::new();
        let state = patch_state("acct");
        let mut queue = state.subscribe(ConnectionId(1));
        state.bootstrap(ConnectionId(1));
        let fetch = |seen: bool| {
            let fetched = FetchedEmail {
                flags: crate::types::MessageFlags::default().with_seen(seen),
                ..email("<f@x>")
            };
            ingest("acct", "inbox", 7, &fetched, None, None, &state)
                .unwrap()
                .0
        };

        let row = fetch(false);
        assert_eq!(
            patches_of(&state, "acct", &mut queue),
            vec![("inbox".to_string(), 1, vec![("insert", row)])]
        );
        assert_eq!(fetch(true), row, "the same row");
        assert_eq!(
            patches_of(&state, "acct", &mut queue),
            vec![("inbox".to_string(), 1, vec![("update", row)])]
        );
        assert_eq!(fetch(true), row, "the same row");
        assert_eq!(patches_of(&state, "acct", &mut queue), Vec::new());
    }

    /// D3e: a refused delete's restore publishes the row it puts back as an
    /// `insert` in its mailbox, with the mailbox's total.
    #[test]
    fn a_restore_publishes_the_row_it_puts_back() {
        let _data = crate::config::test_env::TestDataDir::new();
        let store = Store::open(crate::config::store_path("acct")).unwrap();
        let state = patch_state("acct");
        let mut queue = state.subscribe(ConnectionId(1));
        state.bootstrap(ConnectionId(1));
        let fetched = Fetched {
            uid: 9,
            raw: None,
            email: email("<r@x>"),
            threading: None,
        };

        let restored =
            land_restored(&store, "acct", "inbox", &fetched, &HashSet::new(), &state).unwrap();
        assert!(matches!(restored, Restored::Row(_)));
        let row = read::find_by_message_id(&store, "acct", "<r@x>").unwrap()[0].id;
        assert_eq!(
            patches_of(&state, "acct", &mut queue),
            vec![("inbox".to_string(), 1, vec![("insert", row)])]
        );
    }

    const CONVERSATION_MAILBOXES: [&str; 3] = ["inbox", "Later", "archive"];

    /// What `message.list_conversations` answers for each mailbox of "acct".
    fn fresh_conversations() -> crate::daemon::list_patch::tests::Held {
        let store = Store::open(crate::config::store_path("acct")).unwrap();
        let marks = crate::daemon::notes::NoteMarks::load(&crate::daemon::notes::path());
        CONVERSATION_MAILBOXES
            .iter()
            .map(|mb| {
                let rows = crate::daemon::methods::message::listed_conversation_rows(
                    &store, "acct", mb, &marks,
                );
                (mb.to_string(), rows)
            })
            .collect()
    }

    /// Apply every `conversation.patch` `queue` holds, once the publisher is
    /// done, to `held`; the mailboxes they name, sorted.
    fn apply_conversation_patches(
        state: &Arc<CanonicalState>,
        queue: &mut crate::daemon::state::EventQueue,
        held: &mut crate::daemon::list_patch::tests::Held,
    ) -> Vec<String> {
        crate::daemon::list_patch::flush(state, "acct");
        let patches: Vec<mp_protocol::listing::ConversationPatch> = queue
            .drain_all()
            .into_iter()
            .filter_map(|(_, event)| match event {
                Event::ConversationPatch { payload } => {
                    Some(serde_json::from_value(payload).unwrap())
                }
                _ => None,
            })
            .collect();
        let mut mailboxes: Vec<String> = patches.iter().map(|p| p.mailbox.clone()).collect();
        mailboxes.sort();
        let resets = crate::daemon::list_patch::tests::apply_conversations(held, patches);
        assert_eq!(resets, 0, "a fetch publishes no reset");
        mailboxes
    }

    fn hints(references: &str) -> crate::ingest::ThreadHints {
        crate::ingest::ThreadHints {
            in_reply_to: references.split(' ').next_back().map(str::to_string),
            references: Some(references.to_string()),
            conversation_id: None,
        }
    }

    /// D3h: each `message.fetch` publishes the conversations it alters, in
    /// every mailbox the thread has a member in, so a held conversation list
    /// ends as a fresh one, the fetch that merges two threads across three
    /// mailboxes included.
    #[test]
    fn a_fetch_publishes_the_conversations_it_alters() {
        let _data = crate::config::test_env::TestDataDir::new();
        let state = patch_state("acct");
        let mut queue = state.subscribe(ConnectionId(1));
        state.bootstrap(ConnectionId(1));
        let mut held = fresh_conversations();

        // Each fetch, and whether it alters a conversation.
        let steps: [(&str, i64, &str, Option<&str>, bool); 4] = [
            ("archive", 1, "<a@x>", None, true),
            ("inbox", 2, "<c@x>", Some("<p@x>"), true),
            // The parent of the orphan, itself a reply into the first thread:
            // the orphan's thread merges into it.
            ("Later", 3, "<p@x>", Some("<a@x>"), true),
            // The orphan again, unchanged: nothing to publish (D3i).
            ("inbox", 2, "<c@x>", Some("<p@x>"), false),
        ];
        for (step, (mailbox, uid, mid, references, alters)) in steps.into_iter().enumerate() {
            let threading = references.map(hints);
            ingest(
                "acct",
                mailbox,
                uid,
                &email(mid),
                None,
                threading.as_ref(),
                &state,
            )
            .unwrap();
            let published = apply_conversation_patches(&state, &mut queue, &mut held);
            assert_eq!(
                published.iter().any(|m| m == mailbox),
                alters,
                "step {step}: {published:?}"
            );
            assert_eq!(held, fresh_conversations(), "step {step}");
        }

        let threads: HashSet<String> = held
            .values()
            .flatten()
            .map(|row| row.thread_id.clone())
            .collect();
        assert_eq!(
            threads.len(),
            1,
            "the parent's fetch merged the two threads"
        );
        assert_eq!(held.values().map(Vec::len).sum::<usize>(), 3);
    }

    /// D3h: a refused delete's restore publishes the conversation it puts a
    /// member back into, in its mailbox and in the thread's other mailbox.
    #[test]
    fn a_restore_publishes_the_conversation_it_puts_back_into() {
        let _data = crate::config::test_env::TestDataDir::new();
        let store = Store::open(crate::config::store_path("acct")).unwrap();
        let state = patch_state("acct");
        let mut queue = state.subscribe(ConnectionId(1));
        state.bootstrap(ConnectionId(1));
        let mut held = fresh_conversations();
        ingest("acct", "archive", 1, &email("<p@x>"), None, None, &state).unwrap();
        apply_conversation_patches(&state, &mut queue, &mut held);
        let fetched = Fetched {
            uid: 9,
            raw: None,
            email: email("<r@x>"),
            threading: Some(hints("<p@x>")),
        };

        land_restored(&store, "acct", "inbox", &fetched, &HashSet::new(), &state).unwrap();
        let published = apply_conversation_patches(&state, &mut queue, &mut held);
        assert_eq!(
            published,
            ["archive", "inbox"],
            "both mailboxes of the thread"
        );
        assert_eq!(held, fresh_conversations());
        assert_eq!(held["archive"][0].thread_id, held["inbox"][0].thread_id);
    }
}
