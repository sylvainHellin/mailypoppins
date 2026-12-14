//! The read slice (`message.get`, `message.list`, `message.search`, P4-U4), and
//! the three methods that turn a stored message into a file a client can open:
//! `message.materialise_attachment`, `message.materialise_html` and
//! `message.release_handle` (P3b-U12).
//!
//! `message.html`: the rendition `message.materialise_html` writes, answered
//! inline instead of as a file, for a webview that has no use for a path. Both
//! are built by one function, [`html_rendition`], so their bytes are the same.
//!
//! `message.get`: one message, addressed by `id` (`"<mailbox>/<uid>"`) or by the
//! selector grammar `mp mail show` takes from a user, which the daemon resolves
//! because resolving one needs the store the client no longer has. The result is
//! the record `mp mail show --json` prints ([`crate::read_cmd::ShownMessage`]), so the
//! client renders either answer from the payload alone.
//!
//! `message.attachments`: the parts of one message in reading order, each with
//! the `part` `message.materialise_attachment` takes (PERSO-222), addressed as
//! `message.get` is, a server-search hit included.
//!
//! `message.search`: the ranked hits of the local index, with the params of
//! `mp mail search --local`'s flags. `body_query` is the wire name of `--body`,
//! because `body` is already the "send me the bodies" switch (`--full`).
//!
//! `message.list`: one mailbox of one account, newest first, or - under
//! `projection: "envelope"` - the whole account as the envelope records
//! `mp util dump-mailbox --json` prints.
//!
//! The rows are [`crate::store::read::list_mailbox`]'s, so the daemon answers
//! from the same query, in the same order (`date_sort DESC, id DESC`), as
//! `mp mail list` and the TUI list. `date_sort` is
//! [`crate::parse::resolve_date`]'s sort key, so all three stacks derive a
//! date the same way rather than each parsing the header again, and
//! `date_display` is the `Date:` header as the store holds it, which is the
//! column a listing prints.
//!
//! `total` is how many messages the mailbox holds and ignores `limit`, which is
//! the "In the store: N" of `mp mail list`. `limit: null` and an absent
//! `limit` both mean "all"; `0` means none, since `null` already spells "all"
//! and a number may not mean the opposite of itself.

use std::collections::VecDeque;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use chrono::Utc;
use futures::future::BoxFuture;
use serde_json::{json, Value};

use mp_protocol::listing::{ThreadListing, ThreadMessage};
use mp_protocol::note::NoteState;
use mp_protocol::{RpcError, MAX_RESPONSE_BYTES};

use crate::config::AccountConfig;
use crate::ops::Backend;
use crate::parse::resolve_date;
use crate::pending_ops::{self, OpExecutor};
use crate::selector::{Namespace, Selector, Twins, DRAFTS_MAILBOX};
use crate::store::pool::read_store;
use crate::store::read::{self, MessageRow};
use crate::store::{BlobStore, Store};

use super::super::dispatch::{
    CancelToken, ClientCtx, Dispatcher, DomainError, Method, MethodKind, MethodSpec, Outcome,
    ResourceId, RowsSink,
};
use super::super::handles::{
    handle_dir, reap, remove_handle_dir, HandleId, HandleKind, HandleTable,
};
use super::super::notes::NoteMarks;
use super::super::operations::{OperationHandle, OperationRegistry};
use super::super::server_copies::ServerCopies;
use super::super::state::events::Event;
use super::super::state::{CanonicalState, ConnectionId};
use super::{internal, invalid_params, only_params, string_param};

/// The three read methods, in method-name order.
///
/// All three are queries: they read the store and change nothing, so their
/// answers carry no revision and invalidate no resource. All three are durable,
/// which is what a method that never thought about cancellation means; a read
/// that finishes in milliseconds has no reason to be torn down.
pub const MESSAGE_READ_METHOD_SPECS: [MethodSpec; 3] = [
    MethodSpec::new("message.get", MethodKind::Query, 1),
    MethodSpec::new("message.list", MethodKind::Query, 1),
    MethodSpec::new("message.search", MethodKind::Query, 1),
];

/// The conversation read, declared on its own (`LST-10`, P5-U10d, #0126).
///
/// A query and durable like the three above, served by the same type, and in a
/// separate array for the reason [`MESSAGE_MARKDOWN_METHOD_SPECS`] is one:
/// `tests/daemon_read_slice.rs` pins [`MESSAGE_READ_METHOD_SPECS`] at exactly
/// the three names P4-U4 shipped, so growing it would edit a pinned test to
/// say something it was not written to say.
pub const MESSAGE_THREAD_METHOD_SPECS: [MethodSpec; 1] =
    [MethodSpec::new("message.thread", MethodKind::Query, 1)];

/// The inline HTML rendition, declared on its own for the reason
/// [`MESSAGE_THREAD_METHOD_SPECS`] is.
///
/// A query rather than `ClientIntegration`, unlike `message.materialise_html`
/// whose bytes it answers: it writes no file, mints no handle and leaves the
/// client nothing to release, so the answer is a read like `message.get`'s.
/// Durable, as every read is: it finishes in the time the store read takes.
pub const MESSAGE_HTML_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    mp_protocol::rendition::METHOD_MESSAGE_HTML,
    MethodKind::Query,
    1,
)];

/// The attachment listing (PERSO-222), declared on its own for the reason
/// [`MESSAGE_THREAD_METHOD_SPECS`] is.
///
/// A query and durable, like `message.get`, whose address forms it takes:
/// it reads the store, or for a server-search hit the server's copy, and
/// writes nothing, so it mints no handle and moves no revision.
pub const MESSAGE_ATTACHMENTS_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    mp_protocol::attachment::METHOD_MESSAGE_ATTACHMENTS,
    MethodKind::Query,
    1,
)];

/// One of the six, selected by its own [`MethodSpec`].
///
/// One type for six methods because they share their one dependency and
/// differ only in which of the six bodies below they run; the dispatcher
/// registers six instances, so each still declares itself separately.
pub struct MessageReadMethod {
    /// Which of [`MESSAGE_READ_METHOD_SPECS`],
    /// [`MESSAGE_THREAD_METHOD_SPECS`], [`MESSAGE_HTML_METHOD_SPECS`] or
    /// [`MESSAGE_ATTACHMENTS_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload is visible to the next call.
    pub config: Arc<super::super::config::ConfigStore>,
    /// The server copies downloaded lately, which a hit's `message.get`
    /// shares with the reads that follow it.
    pub copies: Arc<ServerCopies>,
    /// The server fetches of evicted bodies, running or remembered
    /// (PERSO-205), which every instance shares.
    pub bodies: Arc<super::message_body::BodyFetches>,
}

impl Method for MessageReadMethod {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        // The store reads are synchronous and borrow the account's read pool,
        // whose checkout hands the runtime worker on before it waits for a
        // busy pool. A read of one message is a fraction of a millisecond and
        // runs on the task that called it, where the hop to the blocking pool
        // would cost a third of it. A whole-mailbox `message.list` is over a
        // hundred milliseconds of SQLite at tens of thousands of rows, a
        // search tens of milliseconds and the first rendition of a large
        // message the parse of megabytes, which would hold a runtime worker
        // every other connection shares, so [`list_off_thread`] and
        // [`super::read_off_thread`] move them to the blocking pool.
        Box::pin(async move {
            let accounts = self.config.accounts();
            // `message.get` and `message.attachments` are the reads of this
            // family with a server leg: a server-search hit with no row is
            // read from the server's copy, and a row whose body the retention
            // sweep evicted gets it back from there when no blob of its own
            // holds it (PERSO-205).
            let config = self.config.snapshot().config;
            let secrets = config.secrets_backend;
            let server = super::message_eml::ServerLeg {
                secrets,
                copies: &self.copies,
            };
            let body = super::message_body::BodyLeg {
                secrets,
                fetches: &self.bodies,
            };
            let result = match self.spec.name {
                "message.get" if super::message_eml::addresses_hit(&params) => {
                    let presets = &config.notes.presets;
                    super::message_eml::get_hit(&params, &accounts, presets, server, body).await
                }
                "message.get" => get(&params, &accounts, &config.notes.presets, body).await,
                mp_protocol::attachment::METHOD_MESSAGE_ATTACHMENTS
                    if super::message_eml::addresses_hit(&params) =>
                {
                    super::message_eml::attachments_hit(&params, &accounts, server).await
                }
                "message.list" => list_off_thread(params, accounts).await,
                mp_protocol::attachment::METHOD_MESSAGE_ATTACHMENTS => {
                    attachments(&params, &accounts)
                }
                "message.thread" => thread(&params, &accounts),
                mp_protocol::rendition::METHOD_MESSAGE_HTML => {
                    html_or_text(&params, &accounts, config.reader.remote_images, body).await
                }
                name => super::read_off_thread(name, move || search(&params, &accounts)).await,
            };
            result.map(Outcome::query).map_err(DomainError::from)
        })
    }
}

/// Register the six read methods on `dispatcher`.
///
/// The end of a body fetch is published through `canonical` as
/// `message.body_fetched`, a lifecycle event every client receives
/// (PERSO-205).
pub fn register_reads(
    dispatcher: &mut Dispatcher,
    config: Arc<super::super::config::ConfigStore>,
    copies: Arc<ServerCopies>,
    canonical: Arc<CanonicalState>,
) {
    let announce: super::message_body::Announce = Arc::new(move |account, row_id| {
        canonical.publish(Event::Lifecycle {
            kind: mp_protocol::events::KIND_MESSAGE_BODY_FETCHED,
            payload: json!({"account": account, "row_id": row_id}),
        });
    });
    let bodies = Arc::new(super::message_body::BodyFetches::new(
        Arc::clone(&copies),
        announce,
    ));
    for spec in MESSAGE_READ_METHOD_SPECS
        .into_iter()
        .chain(MESSAGE_THREAD_METHOD_SPECS)
        .chain(MESSAGE_HTML_METHOD_SPECS)
        .chain(MESSAGE_ATTACHMENTS_METHOD_SPECS)
    {
        dispatcher.register(Arc::new(MessageReadMethod {
            spec,
            config: Arc::clone(&config),
            copies: Arc::clone(&copies),
            bodies: Arc::clone(&bodies),
        }));
    }
}

/// The `result` of `message.list`, in whichever projection was asked for.
pub fn list(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    if is_envelope_projection(params)? {
        envelopes(params, accounts)
    } else {
        list_read(params, accounts)?.run()
    }
}

/// [`list`] as the dispatcher runs it: the `list` projection on the blocking
/// pool, the mailbox's resolution against the catalogue included, since both
/// borrow the read pool; the envelope projection where it was called.
async fn list_off_thread(
    params: Value,
    accounts: Arc<Vec<AccountConfig>>,
) -> Result<Value, RpcError> {
    if is_envelope_projection(&params)? {
        return envelopes(&params, &accounts);
    }
    super::read_off_thread("message.list", move || list_read(&params, &accounts)?.run()).await
}

/// Whether `projection` asks for envelopes rather than rows; an unknown one is
/// the caller's mistake.
fn is_envelope_projection(params: &Value) -> Result<bool, RpcError> {
    match params.get("projection") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::String(name)) if name == "list" => Ok(false),
        Some(Value::String(name)) if name == "envelope" => Ok(true),
        Some(other) => Err(invalid_params(format!(
            "projection {other} is neither \"list\" nor \"envelope\""
        ))),
    }
}

/// The `list` projection, resolved and not yet read: one mailbox of one
/// account, newest first.
pub(super) struct ListRead {
    name: String,
    mailbox: String,
    limit: Option<usize>,
    path: std::path::PathBuf,
    /// The notes file the rows' `note` is read from (PERSO-315).
    notes: std::path::PathBuf,
}

/// Validate the `list` projection's parameters and gate the account.
fn list_read(params: &Value, accounts: &[AccountConfig]) -> Result<ListRead, RpcError> {
    let name = string_param(params, "account")?;
    let wanted = string_param(params, "mailbox")?;
    let limit = limit_param(params)?;

    let account = super::account::ready_account(accounts, &name)?;
    let mailbox = resolve_mailbox(account, &wanted)?;
    Ok(ListRead::new(name, mailbox, limit))
}

impl ListRead {
    /// The read of `mailbox`, a resolved id, of the ready account `name`.
    ///
    /// The store and notes paths are resolved here, from the thread's data
    /// root: a caller off the runtime thread goes through
    /// [`super::read_off_thread`], which carries a unit test's root to its
    /// worker.
    pub(super) fn new(name: String, mailbox: String, limit: Option<usize>) -> ListRead {
        let path = crate::config::store_path(&name);
        ListRead {
            name,
            mailbox,
            limit,
            path,
            notes: super::super::notes::path(),
        }
    }

    /// Read the rows and build the answer.
    ///
    /// A `limit` pages in SQL and counts separately; `null`, which is what the
    /// TUI sends, is the whole mailbox, whose length is the total. Each row is
    /// serialised from a [`WireRow`] borrowing the stored one, with its
    /// `date_sort` formatted from the column ingest stamped rather than parsed
    /// out of `date_display` again.
    pub(super) fn run(self) -> Result<Value, RpcError> {
        let ListRead {
            name,
            mailbox,
            limit,
            path,
            notes,
        } = self;
        let store = read_store(&path)
            .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
        let (rows, total) = read::list_mailbox_dated(&store, &name, &mailbox, limit)
            .map_err(|e| internal(format!("listing {name}/{mailbox}: {e:#}")))?;
        // The twins of the mailbox (PERSO-244): the rows themselves answer
        // when they are all of it, and the store when a limit cut a twin off.
        let listed = rows.iter().map(|(row, _)| row);
        let twins = if rows.len() == total {
            Twins::among(listed)
        } else {
            read::twins_of(&store, &name, listed)
                .map_err(|e| internal(format!("listing {name}/{mailbox}: {e:#}")))?
        };
        let marks = NoteMarks::load(&notes);
        let messages = rows
            .iter()
            .map(|(row, stamped)| {
                serde_json::to_value(WireRow::new(
                    &name,
                    row,
                    wire_date_sort(row, *stamped),
                    &twins,
                    marks.of_message(&name, row),
                ))
            })
            .collect::<Result<Vec<Value>, _>>()
            .map_err(|e| internal(format!("serialising {name}/{mailbox}: {e}")))?;
        Ok(json!({
            "account": name,
            "mailbox": mailbox,
            "total": total,
            "messages": messages,
        }))
    }
}

/// The wire `date_sort` of a listed row, from the `date_sort` column.
///
/// The column is the unix time ingest derived from the `Date:` header with
/// the RFC 2822 parser [`resolve_date`] uses, so formatting it in UTC is the
/// string `resolve_date` would have returned, without the parse. `0` and
/// `NULL` are the column's "no parsable date" (and the one real date that
/// stamps as `0`, the epoch itself), so those rows, rare by construction, take
/// `resolve_date` and keep its answer exactly. So does a header with a leap
/// second (`23:59:60`): chrono folds it into the unix time but prints the
/// `60` from the parsed value, which only the parse can give back.
fn wire_date_sort(row: &MessageRow, stamped: Option<i64>) -> String {
    wire_date_sort_of(row.date_display.as_deref(), stamped)
}

/// [`wire_date_sort`] from the `Date:` header alone, which is all of the row
/// it reads: what a conversation's dates are rendered from, since it keeps
/// its newest member's header and stamp rather than the row (#0142).
fn wire_date_sort_of(date_display: Option<&str>, stamped: Option<i64>) -> String {
    use chrono::{Datelike, Timelike};

    let at = stamped
        .filter(|secs| *secs != 0 && !date_display.unwrap_or("").contains(":60"))
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0));
    match at {
        // `%Y` pads to four digits inside this range and signs outside it, so
        // the plain integer format is chrono's own spelling here and is several
        // times cheaper than interpreting a strftime string per row.
        Some(at) if (0..=9999).contains(&at.year()) => format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            at.year(),
            at.month(),
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        ),
        Some(at) => at.format("%Y-%m-%dT%H:%M:%S").to_string(),
        None => resolve_date(&date_display.map(str::to_string), &None, Path::new("")).1,
    }
}

/// One stored row on the wire.
///
/// `from`, `to`, `subject` and `date_display` travel as `""` rather than
/// `null`, because the shape says `str`. `cc`, `reply_to` and `bcc` are
/// `str|null` instead: the header pane prints each of them only when the
/// message carried one (#0096), so a client's row holds an option and a
/// flattened `""` would make an absent Cc indistinguishable from an empty one.
///
/// `flags` carries the four axes of [`crate::types::MessageFlags`], `flagged`
/// (`\Flagged`, the star of #0007) included since P5-U4: it is what the TUI
/// list renders as its own marker, and the version that adds it is this one.
///
/// Both dates are here because neither can be derived from the other:
/// `date_sort` is `resolve_date`'s UTC sort key, and `date_display` is the
/// `Date:` header as the store holds it, which is the column a listing prints.
/// A client renders from the wire alone rather than reading the store beside
/// the daemon.
///
/// `id` is `messages.id`, the synthetic row key. It is here because it is the
/// identity a TUI client holds for a listed row (`MessageRef`, #0050) and the
/// address it hands back to [`get`]; it is per-store and per-session, it
/// survives no rebuild (`.agents/plans/preview-latency.md`, "hole 1"), and a
/// client that persisted one would be naming a row that may since have become
/// another message.
///
/// `selector` is the canonical `mp://<account>/<mailbox>/<key>` of the row,
/// narrowed to `/<uid>` when its mailbox holds another row under the same
/// Message-ID (`twins`, PERSO-244), so two copies listed side by side never
/// print one selector. It is
/// rendered here by [`Selector::for_listed`] rather than composed by a client
/// out of `message_id` and the answer's mailbox (`RD-07`, #0126). A client
/// could compose it, since `mp_core::selector` is a shared module; it may not,
/// because that would be a second implementation of the percent-encoding and
/// of `message_key`'s normalisation, and `tests/cli_selector_contract.rs` pins
/// only the CLI's spelling. The cost is the sixteenth key of a row, about
/// forty bytes of ASCII, paid once per listing rather than once per copy.
///
/// A row read without its `date_sort` column, which is what a search hit is,
/// takes it from [`resolve_date`]; a listing formats the column instead
/// ([`ListRead::run`]). Both serialise the one [`WireRow`].
///
/// `note` is the state of the note on the message (PERSO-315), absent when it
/// has none.
pub fn to_json(account: &str, row: &MessageRow, twins: &Twins, note: Option<NoteState>) -> Value {
    let (_display, date_sort) = resolve_date(&row.date_display, &None, Path::new(""));
    serde_json::to_value(WireRow::new(account, row, date_sort, twins, note))
        .expect("a row of strings, integers and booleans serialises")
}

/// [`to_json`]'s row, borrowing the stored one rather than cloning it.
///
/// The fields are declared in key order on purpose: `serde_json` without
/// `preserve_order` sorts an object's keys, which is the order the `json!`
/// literal this replaced put on the wire, so a row serialises to the same
/// bytes whichever way it is built (`a_wire_row_is_the_json_literal_it_replaced`).
#[derive(serde::Serialize)]
struct WireRow<'a> {
    bcc: Option<&'a str>,
    cc: Option<&'a str>,
    date_display: &'a str,
    date_sort: String,
    flags: WireFlags,
    from: &'a str,
    has_attachments: bool,
    id: i64,
    is_invite: bool,
    message_id: &'a str,
    /// Absent when the message has no note, so a row without one is the row
    /// it was before notes existed, byte for byte.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<NoteState>,
    reply_to: Option<&'a str>,
    #[serde(serialize_with = "serialize_display")]
    selector: Selector,
    subject: &'a str,
    to: &'a str,
    uid: i64,
}

/// The four flag axes of a [`WireRow`], in key order for the same reason.
#[derive(serde::Serialize)]
struct WireFlags {
    answered: bool,
    flagged: bool,
    forwarded: bool,
    seen: bool,
}

impl<'a> WireRow<'a> {
    fn new(
        account: &str,
        row: &'a MessageRow,
        date_sort: String,
        twins: &Twins,
        note: Option<NoteState>,
    ) -> Self {
        let flags = row.flags();
        WireRow {
            bcc: row.bcc.as_deref(),
            cc: row.cc.as_deref(),
            date_display: row.date_display.as_deref().unwrap_or_default(),
            date_sort,
            flags: WireFlags {
                answered: flags.answered,
                flagged: flags.flagged,
                forwarded: flags.forwarded,
                seen: flags.seen,
            },
            from: row.from.as_deref().unwrap_or_default(),
            has_attachments: row.has_attachments,
            id: row.id,
            is_invite: row.is_invite,
            message_id: &row.message_id,
            note,
            reply_to: row.reply_to.as_deref(),
            selector: Selector::for_listed(account, row, twins),
            subject: row.subject.as_deref().unwrap_or_default(),
            to: row.to.as_deref().unwrap_or_default(),
            uid: row.uid,
        }
    }
}

/// A field serialised as its `Display` string, without a `String` in between.
fn serialize_display<S: serde::Serializer>(
    value: &impl std::fmt::Display,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

// ---------------------------------------------------------------------------
// The streamed listing (#0138)
// ---------------------------------------------------------------------------

/// The streamed whole-mailbox listing, declared on its own for the reason
/// [`MESSAGE_HTML_METHOD_SPECS`] is.
///
/// An operation, because the rows travel after the answer as `message.rows`
/// chunks and the stream settles with `operation.finished`; `client_scoped`,
/// because the rows are addressed to one connection and once it is gone
/// nobody can read them.
pub const MESSAGE_STREAM_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    mp_protocol::listing::METHOD_MESSAGE_LIST_STREAM,
    MethodKind::Operation,
    1,
)
.client_scoped()];

/// The byte budget of one chunk's rows: a chunk closes once its encoded rows
/// reach it, so a chunk frame is at most this plus one row plus the envelope,
/// sixteen times under [`MAX_RESPONSE_BYTES`].
///
/// A byte budget rather than a row count, because a row's size varies with its
/// subject and recipients and the cap is in bytes. At the 488 bytes a row of
/// `examples/mkfixture.rs` costs, it is about 2150 rows a chunk.
pub const ROWS_CHUNK_BYTES: usize = 1 << 20;

/// Test hook: overrides [`ROWS_CHUNK_BYTES`], in bytes, so a test streams
/// several chunks out of a few thousand rows. Unset, unparseable or zero means
/// the default: a daemon may not change behaviour over a stray variable.
///
/// Read once, when the method is registered, on the
/// [`HANDLE_TTL_ENV`](super::super::handles::HANDLE_TTL_ENV) precedent.
pub const ROWS_CHUNK_BYTES_ENV: &str = "MAILYPOPPINS_DAEMON_ROWS_CHUNK_BYTES";

/// [`ROWS_CHUNK_BYTES`], with [`ROWS_CHUNK_BYTES_ENV`] honoured.
fn rows_chunk_bytes() -> usize {
    std::env::var(ROWS_CHUNK_BYTES_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|bytes| *bytes > 0)
        .unwrap_or(ROWS_CHUNK_BYTES)
}

/// `message.list_stream`: one whole mailbox, read before the answer and
/// streamed to the calling connection after it.
pub struct MessageListStream {
    /// The live configuration, so a reload is visible to the next call.
    pub config: Arc<super::super::config::ConfigStore>,
    /// The registry the stream's operation is started in.
    pub operations: Arc<OperationRegistry>,
    /// The chunk budget, [`ROWS_CHUNK_BYTES`] unless a test lowered it.
    pub chunk_bytes: usize,
}

impl Method for MessageListStream {
    fn spec(&self) -> MethodSpec {
        MESSAGE_STREAM_METHOD_SPECS[0]
    }

    fn call<'a>(
        &'a self,
        ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(start_stream(
            self.spec(),
            ctx,
            params,
            &self.config,
            &self.operations,
            self.chunk_bytes,
            |name, mailbox, path| {
                read_dated(name, mailbox, path).map(|rows| {
                    // The whole mailbox, so the rows name its twins
                    // themselves (PERSO-244).
                    let twins = Twins::among(rows.iter().map(|(row, _)| row));
                    StreamRows::Flat(rows, twins)
                })
            },
        ))
    }
}

/// The conversation listing, declared on its own beside
/// [`MESSAGE_STREAM_METHOD_SPECS`] for the reason that array is one (#0142).
///
/// The flat stream's mechanics exactly: an operation, `client_scoped`, its
/// rows as `message.conversations` chunks of [`ROWS_CHUNK_BYTES`].
pub const MESSAGE_CONVERSATION_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    mp_protocol::listing::METHOD_MESSAGE_LIST_CONVERSATIONS,
    MethodKind::Operation,
    1,
)
.client_scoped()];

/// `message.list_conversations`: one mailbox as conversations, read before
/// the answer and streamed to the calling connection after it (#0142).
pub struct MessageListConversations {
    /// The live configuration, so a reload is visible to the next call.
    pub config: Arc<super::super::config::ConfigStore>,
    /// The registry the stream's operation is started in.
    pub operations: Arc<OperationRegistry>,
    /// The chunk budget, [`ROWS_CHUNK_BYTES`] unless a test lowered it.
    pub chunk_bytes: usize,
}

impl Method for MessageListConversations {
    fn spec(&self) -> MethodSpec {
        MESSAGE_CONVERSATION_METHOD_SPECS[0]
    }

    fn call<'a>(
        &'a self,
        ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(start_stream(
            self.spec(),
            ctx,
            params,
            &self.config,
            &self.operations,
            self.chunk_bytes,
            read_conversations,
        ))
    }
}

/// The body both streamed listings share: validate, read the whole mailbox
/// before the answer, start the operation, and hand the rows to a producer on
/// the blocking pool.
async fn start_stream(
    spec: MethodSpec,
    ctx: &ClientCtx,
    params: Value,
    config: &super::super::config::ConfigStore,
    operations: &OperationRegistry,
    chunk_bytes: usize,
    read: fn(&str, &str, &Path) -> Result<StreamRows, RpcError>,
) -> Result<Outcome, DomainError> {
    only_params(spec.name, &params, &["account", "mailbox"])?;
    let accounts = config.accounts();
    // The whole read before the answer, on the blocking pool, the mailbox's
    // resolution against the catalogue included: every refusal is the
    // call's own error, no operation id is issued for a call that cannot
    // succeed, and `total` is exactly what the stream will carry.
    let (name, mailbox, rows, marks) = super::read_off_thread(spec.name, move || {
        let ListRead {
            name,
            mailbox,
            path,
            notes,
            ..
        } = list_read(&params, &accounts)?;
        let marks = NoteMarks::load(&notes);
        read(&name, &mailbox, &path).map(|rows| (name, mailbox, rows, marks))
    })
    .await?;
    let Some(sink) = ctx.rows.clone() else {
        return Err(DomainError::internal(format!(
            "{} needs a connection to stream to, and this caller has none",
            spec.name
        )));
    };
    let total = rows.len();

    let (id, handle) = operations.start(
        ConnectionId(ctx.connection_id),
        spec.cancel_scope,
        spec.name,
    );
    handle.set_running();
    let answer = json!({
        "operation_id": id.as_str(),
        "account": name,
        "mailbox": mailbox,
        "total": total,
    });
    let job = StreamJob {
        account: name,
        mailbox,
        rows,
        marks,
        handle,
        sink,
        chunk_bytes,
    };
    tokio::task::spawn_blocking(move || job.run());
    Ok(Outcome::query(answer))
}

/// Register `message.list_stream` and `message.list_conversations` on
/// `dispatcher`.
pub fn register_stream(
    dispatcher: &mut Dispatcher,
    config: Arc<super::super::config::ConfigStore>,
    operations: Arc<OperationRegistry>,
) {
    dispatcher.register(Arc::new(MessageListStream {
        config: Arc::clone(&config),
        operations: Arc::clone(&operations),
        chunk_bytes: rows_chunk_bytes(),
    }));
    dispatcher.register(Arc::new(MessageListConversations {
        config,
        operations,
        chunk_bytes: rows_chunk_bytes(),
    }));
}

/// Every row of one mailbox, newest first, with its stamped `date_sort`.
fn read_dated(name: &str, mailbox: &str, path: &Path) -> Result<Vec<read::DatedRow>, RpcError> {
    let store =
        read_store(path).map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let (rows, _total) = read::list_mailbox_dated(&store, name, mailbox, None)
        .map_err(|e| internal(format!("listing {name}/{mailbox}: {e:#}")))?;
    Ok(rows)
}

/// Every conversation of one mailbox, newest first, `has_draft` set from the
/// drafts index (#0142).
fn read_conversations(name: &str, mailbox: &str, path: &Path) -> Result<StreamRows, RpcError> {
    let store =
        read_store(path).map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let mut conversations = read::list_conversations(&store, name, mailbox).map_err(|e| {
        internal(format!(
            "listing the conversations of {name}/{mailbox}: {e:#}"
        ))
    })?;
    let twins = finish_conversations(&store, name, &mut conversations)
        .map_err(|e| internal(format!("listing {name}/{mailbox}: {e:#}")))?;
    Ok(StreamRows::Conversations(conversations, twins))
}

/// What the store read leaves to the daemon on folded `conversations`, the
/// listing's and a `conversation.patch`'s alike: `has_draft` from the drafts
/// index, and the twins their `latest` selectors are narrowed by.
fn finish_conversations(
    store: &Store,
    account: &str,
    conversations: &mut [read::Conversation],
) -> anyhow::Result<Twins> {
    mark_drafts(store, account, conversations)?;
    // A conversation folds a Message-ID held twice into one member, so its
    // latest row can be a copy whose twin it left out (PERSO-244); a
    // conversation of one row has none, which keeps the probes to the
    // conversations that hold more than one.
    read::twins_of(
        store,
        account,
        conversations
            .iter()
            .filter(|conversation| conversation.member_ids.len() > 1)
            .map(|conversation| &conversation.latest.0),
    )
}

/// The conversations of `mailbox` that `keys` name, each as
/// `message.list_conversations` sends it, in its order: the rows of a
/// `conversation.patch` (D3h). A key the mailbox no longer lists has no row.
pub(crate) fn conversation_rows_of(
    store: &Store,
    account: &str,
    mailbox: &str,
    keys: &[String],
    marks: &NoteMarks,
) -> anyhow::Result<Vec<mp_protocol::listing::ConversationRow>> {
    let mut conversations = read::list_conversations_of(store, account, mailbox, keys)?;
    let twins = finish_conversations(store, account, &mut conversations)?;
    conversations
        .iter()
        .map(|conversation| {
            let wire =
                serde_json::to_value(WireConversation::new(account, conversation, &twins, marks))?;
            Ok(serde_json::from_value(wire)?)
        })
        .collect()
}

/// Every conversation of `mailbox` as `message.list_conversations` streams
/// it, the fresh listing a test holds the published rows against.
#[cfg(test)]
pub(crate) fn listed_conversation_rows(
    store: &Store,
    account: &str,
    mailbox: &str,
    marks: &NoteMarks,
) -> Vec<mp_protocol::listing::ConversationRow> {
    let mut conversations = read::list_conversations(store, account, mailbox).unwrap();
    let twins = finish_conversations(store, account, &mut conversations).unwrap();
    conversations
        .iter()
        .map(|conversation| {
            let wire =
                serde_json::to_value(WireConversation::new(account, conversation, &twins, marks))
                    .unwrap();
            serde_json::from_value(wire).unwrap()
        })
        .collect()
}

/// Set `has_draft` on every listed conversation an indexed draft answers or
/// forwards a member of (#0142).
///
/// The drafts are tens of rows; each names a `Message-ID`, which the
/// `messages_message_id` index resolves to the rows that carry it and so to
/// their conversation. A row of the `drafts` mailbox is no member of anything,
/// and a row with no `thread_id` is the conversation its own `Message-ID`
/// keys, as the listing keys it.
fn mark_drafts(
    store: &Store,
    account: &str,
    conversations: &mut [read::Conversation],
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let drafts = crate::store::drafts::linked(store, account)
        .with_context(|| format!("reading the drafts index of {account}"))?;
    if drafts.is_empty() {
        return Ok(());
    }
    let at: std::collections::HashMap<String, usize> = conversations
        .iter()
        .enumerate()
        .map(|(index, conversation)| (conversation.thread_id.clone(), index))
        .collect();
    for draft in &drafts {
        let rows = read::find_by_message_id(store, account, &draft.source)
            .with_context(|| format!("resolving {} of {account}", draft.source))?;
        for row in rows.iter().filter(|row| row.mailbox != DRAFTS_MAILBOX) {
            let key = row.thread_id.as_deref().unwrap_or(&row.message_id);
            if let Some(&index) = at.get(key) {
                conversations[index].has_draft = true;
            }
        }
    }
    Ok(())
}

/// What one stream carries, already read: the flat listing's rows or the
/// conversation listing's conversations, each with the twins its selectors
/// are narrowed by (PERSO-244).
enum StreamRows {
    Flat(Vec<read::DatedRow>, Twins),
    Conversations(Vec<read::Conversation>, Twins),
}

impl StreamRows {
    fn len(&self) -> usize {
        match self {
            StreamRows::Flat(rows, _) => rows.len(),
            StreamRows::Conversations(rows, _) => rows.len(),
        }
    }

    /// The notification method the stream's chunks travel under.
    fn method(&self) -> &'static str {
        match self {
            StreamRows::Flat(..) => mp_protocol::METHOD_MESSAGE_ROWS,
            StreamRows::Conversations(..) => mp_protocol::METHOD_MESSAGE_CONVERSATIONS,
        }
    }

    /// Encode row `index` into `chunks`, its `note` read from `marks`.
    fn push(
        &self,
        account: &str,
        index: usize,
        chunks: &mut ChunkEncoder,
        marks: &NoteMarks,
    ) -> Result<(), ChunkError> {
        match self {
            StreamRows::Flat(rows, twins) => {
                let (row, stamped) = &rows[index];
                chunks.push(&WireRow::new(
                    account,
                    row,
                    wire_date_sort(row, *stamped),
                    twins,
                    marks.of_message(account, row),
                ))
            }
            StreamRows::Conversations(rows, twins) => {
                chunks.push(&WireConversation::new(account, &rows[index], twins, marks))
            }
        }
    }
}

/// One conversation on the wire, `mp_protocol::listing::ConversationRow`
/// borrowing the folded one (#0142).
///
/// The fields are declared in key order, and `latest` is a [`WireRow`], for
/// the reason [`WireRow`]'s are: the hand-built frame is then `frame::encode`
/// of the same notification as a `Value`, byte for byte.
#[derive(serde::Serialize)]
struct WireConversation<'a> {
    count: usize,
    date_display: &'a str,
    date_sort: String,
    flagged: bool,
    has_attachments: bool,
    has_draft: bool,
    latest: WireRow<'a>,
    mailboxes: &'a [String],
    member_ids: &'a [i64],
    /// The most pressing state among the notes on the members, absent when
    /// none has one, so a conversation without notes is the row it was before
    /// them, byte for byte.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<NoteState>,
    /// `[date_sort, id]` of the newest member's stamp and of `latest`, the
    /// key the listing is sorted by, descending (D3h).
    ord: [i64; 2],
    participants: &'a [String],
    thread_id: &'a str,
    unread: usize,
}

impl<'a> WireConversation<'a> {
    /// The conversation, its `latest` row's `note` and its own read from
    /// `marks`: the latest message's note, and the most pressing over every
    /// member in every mailbox.
    fn new(
        account: &str,
        conversation: &'a read::Conversation,
        twins: &Twins,
        marks: &NoteMarks,
    ) -> Self {
        let (latest, latest_stamp) = &conversation.latest;
        let date_display = conversation.date_display.as_deref();
        WireConversation {
            count: conversation.count,
            date_display: date_display.unwrap_or_default(),
            date_sort: wire_date_sort_of(date_display, conversation.date_sort),
            flagged: conversation.flagged,
            has_attachments: conversation.has_attachments,
            has_draft: conversation.has_draft,
            latest: WireRow::new(
                account,
                latest,
                wire_date_sort(latest, *latest_stamp),
                twins,
                marks.of_message(account, latest),
            ),
            mailboxes: &conversation.mailboxes,
            member_ids: &conversation.member_ids,
            note: marks
                .of_conversation(account, conversation.message_ids.iter().map(String::as_str)),
            ord: {
                let (date, id) = crate::store::window::key_of(conversation.date_sort, latest.id);
                [date, id]
            },
            participants: &conversation.participants,
            thread_id: &conversation.thread_id,
            unread: conversation.unread,
        }
    }
}

/// One stream's producer: the owned rows of the read, encoded one chunk at a
/// time and handed to the connection's writer.
///
/// Runs on the blocking pool, so the encoding stays off the runtime workers
/// the way the read does, and parks in [`RowsSink::blocking_send`] when the
/// connection's channel is full, so a client that stops reading costs four
/// chunks and no more.
struct StreamJob {
    account: String,
    mailbox: String,
    rows: StreamRows,
    /// The note states the rows carry (PERSO-315).
    marks: NoteMarks,
    handle: OperationHandle,
    sink: RowsSink,
    chunk_bytes: usize,
}

impl StreamJob {
    /// Stream every row and settle the operation.
    ///
    /// The token is observed between chunks. A cancel has already settled the
    /// operation by the time the token reads shut, and a connection that is
    /// gone is cancelled by its disconnect, so neither path settles anything
    /// here; `operation.finished` is published only after the last chunk is in
    /// the channel, which is half of what puts every chunk ahead of a
    /// `succeeded` finish on the wire.
    fn run(self) {
        let StreamJob {
            account,
            mailbox,
            rows,
            marks,
            handle,
            sink,
            chunk_bytes,
        } = self;
        let token = handle.token.clone();
        let id = handle.id();
        let mut chunks =
            ChunkEncoder::new(rows.method(), id.as_str(), chunk_bytes, MAX_RESPONSE_BYTES);
        let send = |chunks: &mut ChunkEncoder| -> bool {
            while let Some(frame) = chunks.next_frame() {
                if token.is_cancelled() || !sink.blocking_send(frame, token.clone()) {
                    return false;
                }
            }
            true
        };

        for index in 0..rows.len() {
            if let Err(error) = rows.push(&account, index, &mut chunks, &marks) {
                handle.fail(error.into_domain(&account, &mailbox, index));
                return;
            }
            if !send(&mut chunks) {
                return;
            }
        }
        chunks.finish();
        if !send(&mut chunks) {
            return;
        }
        handle.succeed(json!({
            "account": account,
            "mailbox": mailbox,
            "total": rows.len(),
        }));
    }
}

/// What closes a `message.rows` frame, after its last row.
const ROWS_FRAME_SUFFIX: &[u8] = b"]}}\n";

/// Why a row could not be put into a chunk.
#[derive(Debug, PartialEq)]
enum ChunkError {
    /// The row's own frame, alone in a chunk, is over the response cap.
    TooLarge { limit: usize, seen: usize },
    /// `serde_json` refused the row, which a row of strings, integers and
    /// booleans never makes it do.
    Encode(String),
}

impl ChunkError {
    /// The error the stream's operation fails with.
    fn into_domain(self, account: &str, mailbox: &str, index: usize) -> DomainError {
        match self {
            ChunkError::TooLarge { limit, seen } => DomainError::new(
                mp_protocol::ErrorCode::FrameTooLarge,
                format!(
                    "row {index} of {account}/{mailbox} needs a {seen}-byte frame, \
                     over the {limit}-byte response cap"
                ),
                Some(json!({"limit": limit, "seen": seen})),
            ),
            ChunkError::Encode(error) => DomainError::internal(format!(
                "serialising row {index} of {account}/{mailbox}: {error}"
            )),
        }
    }
}

/// Builds `message.rows` or `message.conversations` frames as bytes, one chunk
/// at a time; the method is the constructor's argument (#0142).
///
/// The envelope is written by hand and each row with `serde_json::to_writer`,
/// so no `Value` tree is built for a row. The keys are in sorted order at
/// every level, which is what `serde_json` without `preserve_order` writes for
/// a `Value`, so a frame is byte for byte what `frame::encode` of the same
/// notification as a `Value` produces
/// (`a_chunk_frame_is_frame_encode_of_the_same_notification`).
struct ChunkEncoder {
    /// The notification method every frame carries.
    method: &'static str,
    /// The operation id, already a JSON string literal.
    operation_id: String,
    /// A chunk closes once its rows reach this many bytes.
    budget: usize,
    /// No frame may exceed this, terminator included.
    cap: usize,
    /// The open chunk's frame so far, envelope included.
    buf: Vec<u8>,
    /// How much of `buf` is the envelope prefix.
    prefix_len: usize,
    /// The stream position of the open chunk's first row.
    offset: usize,
    /// How many rows the open chunk holds.
    count: usize,
    /// Closed frames not yet handed out.
    ready: VecDeque<Vec<u8>>,
}

impl ChunkEncoder {
    fn new(method: &'static str, operation_id: &str, budget: usize, cap: usize) -> Self {
        ChunkEncoder {
            method,
            operation_id: Value::String(operation_id.to_string()).to_string(),
            budget,
            cap,
            buf: Vec::new(),
            prefix_len: 0,
            offset: 0,
            count: 0,
            ready: VecDeque::new(),
        }
    }

    /// Start a chunk at the current offset.
    fn open(&mut self) {
        use std::io::Write as _;

        self.buf = Vec::with_capacity(self.budget.saturating_add(self.budget / 8).min(self.cap));
        // Writing into a `Vec` cannot fail.
        let _ = write!(
            self.buf,
            r#"{{"jsonrpc":"2.0","method":"{}","params":{{"offset":{},"operation_id":{},"rows":["#,
            self.method, self.offset, self.operation_id
        );
        self.prefix_len = self.buf.len();
    }

    /// Append one row, closing the chunk once its rows reach the budget.
    ///
    /// A row that would push a non-empty chunk over the cap closes that chunk
    /// without it and opens the next one with it, so every frame stays under
    /// the cap however the budget and the row sizes fall; a row whose frame
    /// would be over the cap even alone is [`ChunkError::TooLarge`].
    fn push(&mut self, row: &impl serde::Serialize) -> Result<(), ChunkError> {
        if self.count == 0 {
            self.open();
        }
        let mark = self.buf.len();
        if self.count > 0 {
            self.buf.push(b',');
        }
        let start = self.buf.len();
        serde_json::to_writer(&mut self.buf, row).map_err(|e| ChunkError::Encode(e.to_string()))?;
        if self.buf.len() + ROWS_FRAME_SUFFIX.len() > self.cap {
            if self.count > 0 {
                let bytes = self.buf[start..].to_vec();
                self.buf.truncate(mark);
                self.close();
                self.open();
                self.buf.extend_from_slice(&bytes);
            }
            let seen = self.buf.len() + ROWS_FRAME_SUFFIX.len();
            if seen > self.cap {
                // Nothing of this chunk is handed out: the operation fails.
                self.buf.clear();
                return Err(ChunkError::TooLarge {
                    limit: self.cap,
                    seen,
                });
            }
        }
        self.count += 1;
        if self.buf.len() - self.prefix_len >= self.budget {
            self.close();
        }
        Ok(())
    }

    /// Close the open chunk, which must hold at least one row.
    fn close(&mut self) {
        self.buf.extend_from_slice(ROWS_FRAME_SUFFIX);
        self.ready.push_back(std::mem::take(&mut self.buf));
        self.offset += self.count;
        self.count = 0;
    }

    /// Close the last chunk, if it holds anything: a stream of zero rows
    /// sends no chunk at all.
    fn finish(&mut self) {
        if self.count > 0 {
            self.close();
        }
    }

    /// The oldest closed frame not yet handed out.
    fn next_frame(&mut self) -> Option<Vec<u8>> {
        self.ready.pop_front()
    }
}

/// The `envelope` projection: `mp util dump-mailbox --json` for one account.
///
/// Per account and across every selected mailbox in one answer, because the
/// dump's sort key is `(account, mailbox, date_sort, message_id, subject, uid)`
/// and a client that merged per-mailbox answers would be re-implementing it.
/// The records are [`crate::dump::EnvelopeRecord`], so the client re-serialises
/// them with `dump::to_ndjson` and the NDJSON ordering contract, the field order
/// and the null handling stay in the one place that already owns them.
///
/// A mailbox name that is not one of the account's selects nothing rather than
/// failing, exactly as [`crate::dump::collect_records`] treats an unmatched
/// filter: the dump answers about what it found, and a filter is a narrowing
/// rather than an assertion.
fn envelopes(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(accounts, &name)?;
    let filter = mailbox_filter(params)?;
    let records = crate::dump::collect_records(std::slice::from_ref(account), &filter);
    Ok(json!({"account": name, "records": records}))
}

/// The `result` of `message.get`: the record `mp mail show --json` prints.
///
/// `body` defaults to `true` and its absence is not its nullity: with
/// `body: false` the key is gone, and with the default it is present and `null`
/// when the row has no text body. `mp mail show` prints its "no text body" line
/// for exactly that `null`.
///
/// A row whose body blob the retention sweep evicted gets its body back here
/// ([`super::message_body`], PERSO-205), from a blob of its own at once or
/// from the server. The server leg does not hold the answer: `body` is
/// `null` and `body_pending` says the body is on its way until
/// `message.body_fetched` announces the end, unless `wait_for_body` asked
/// the answer to wait for it. When neither source answers, `body` stays
/// `null` and `body_unavailable` says why, so a reader can tell a lost body
/// from a message with no text.
///
/// `note: true` adds the note on the message and its preset's label, which
/// a reader shows in a band over the body: the open is one request rather
/// than a `message.get` and a `note.get` (D4).
pub(super) async fn get(
    params: &Value,
    accounts: &[AccountConfig],
    presets: &[mp_protocol::note::NotePreset],
    leg: super::message_body::BodyLeg<'_>,
) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    // A drafts selector is refused before the store is asked about, so an
    // account with no store yet answers the same refusal rather than "run
    // `mp sync`", which no sync would make true (PERSO-316).
    super::account::configured_account(accounts, &name)?;
    refuse_a_draft(params, &name)?;
    let account = super::account::ready_account(accounts, &name)?;
    let wants_body = flag_param(params, "body", true)?;
    let wait = flag_param(params, "wait_for_body", false)?;
    let body_limit = body_limit_param(params)?;
    let wants_note = flag_param(params, "note", false)?;

    // The store is read and closed before any await: the server leg is
    // seconds of network, and the connection is not `Sync`.
    let (row, mut shown, missing) = {
        let store = read_store(&crate::config::store_path(&name))
            .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
        let row = address(params, &store, &name)?;
        let blobs = BlobStore::new(crate::config::blobs_dir(&name));
        let shown = crate::read_cmd::shown_message_with(&store, &blobs, &name, &row, wants_body);
        // A body just read is a blob that is there: only a row that showed
        // none can be one the retention sweep evicted, so only that one
        // reads its blob a second time to tell.
        let missing = wants_body && shown.body.is_none() && read::body_is_missing(&blobs, &row);
        (row, shown, missing)
    };
    if missing {
        use super::message_body::Recovered;
        match super::message_body::recover(account, &row, leg, wait).await {
            Recovered::Body(body) => {
                shown.body = Some(body)
                    .filter(|body| !body.is_empty())
                    .map(|body| mp_core::body::for_reading(&body));
            }
            Recovered::Pending => {
                shown.body_pending = Some(super::message_body::BODY_PENDING.to_string());
            }
            Recovered::Unavailable(why) => shown.body_unavailable = Some(why),
        }
    }

    // The cut is made on the text a reader sees, after `for_reading` and
    // after a recovered body, so it is the head of what the whole answer
    // would have shown.
    let truncated = match (body_limit, shown.body.as_mut()) {
        (Some(limit), Some(body)) => match mp_core::body::cut_for_preview(body, limit) {
            Some(head) => {
                let end = head.len();
                body.truncate(end);
                true
            }
            None => false,
        },
        _ => false,
    };

    let mut result = serde_json::to_value(&shown).map_err(|e| {
        internal(format!(
            "serialising {name}:{}/{}: {e}",
            row.mailbox, row.uid
        ))
    })?;
    let note = if wants_note {
        Some(note_of(&name, &row, accounts).await)
    } else {
        None
    };
    if let Some(object) = result.as_object_mut() {
        if !wants_body {
            object.remove("body");
        } else if truncated {
            object.insert("body_truncated".to_string(), Value::Bool(true));
        }
        if let Some(Some(note)) = note {
            if let Some(label) = note
                .as_ref()
                .and_then(|note| super::note::preset_label(note, presets))
            {
                object.insert("note_label".to_string(), Value::String(label));
            }
            object.insert(
                "note".to_string(),
                serde_json::to_value(note).unwrap_or(Value::Null),
            );
        }
    }
    Ok(result)
}

/// The note on `row` for a `message.get` answer, as `note.get` answers it and
/// on a blocking thread as `note.get` reads it (D4); the caller adds
/// `note_label` when a configured preset names its preset.
///
/// The notes file is read after the body, outside the store's scope. `None`
/// is a file that cannot be read, which leaves both keys out rather than
/// failing the read of the message: the reader still shows the body and asks
/// `note.get`, which reports the failure, as a reader of an older daemon does.
async fn note_of(
    account: &str,
    row: &MessageRow,
    accounts: &[AccountConfig],
) -> Option<Option<mp_protocol::note::Note>> {
    let on = super::super::notes::NoteKey::message(account, &row.message_id);
    let accounts = accounts.to_vec();
    let read = super::note::blocking(move || {
        Ok(super::note::note_on(
            &super::super::notes::path(),
            &on,
            &accounts,
        )?)
    })
    .await;
    match read {
        Ok(note) => Some(note),
        Err(e) => {
            log::warn!("[daemon] reading the note on message {}: {e}", row.id);
            None
        }
    }
}

/// `body_limit` of `message.get`: the most bytes of the body to answer, for a
/// preview pane that shows a head of it. Optional and unsigned; anything else
/// is `-32602`.
fn body_limit_param(params: &Value) -> Result<Option<usize>, RpcError> {
    match params.get("body_limit") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(|limit| Some(limit.min(usize::MAX as u64) as usize))
            .ok_or_else(|| {
                invalid_params("body_limit is a non-negative integer, or null for the whole body")
            }),
    }
}

/// The refusal of a drafts selector handed to `message.get`, which reads
/// received mail, naming the commands that read a draft (PERSO-316).
///
/// The sentence is [`drafts_selector`]'s; the way forward is added here alone,
/// because `message.get` is the read of one message, which `mp mail show` and
/// `mp mail export` both go through, and reading the draft is the right advice for
/// a command that reads a message and not for a move, a flag or a reply.
/// `Ok` for anything that is not a drafts selector, which [`address`] then
/// resolves or refuses in its own words.
fn refuse_a_draft(params: &Value, account: &str) -> Result<(), RpcError> {
    match drafts_selector(params, account) {
        None => Ok(()),
        Some((refused, draft)) => Err(invalid_params(format!(
            "{refused}. To read the draft, run `mp {draft}`, or `mp draft path {draft}` for its file; \
             `mp draft list` lists the drafts"
        ))),
    }
}

/// The selector `params` names when it is a drafts selector, with its refusal
/// in [`crate::selector::parse_in`]'s words, which every received method
/// raises, and the draft it names; `None` for anything else, which
/// [`address`] then resolves or refuses in its own words (PERSO-316).
///
/// A method that reads received mail asks this after the account check and
/// before the store check, so an account with no store yet answers the same
/// refusal rather than "run `mp sync`", which no sync would make true.
fn drafts_selector(params: &Value, account: &str) -> Option<(String, Selector)> {
    let selector = params.get("selector").and_then(Value::as_str)?;
    let mailbox = params.get("mailbox").and_then(Value::as_str);
    let parts = crate::selector::parse(selector).ok()?;
    // The selector's own mailbox segment wins over `--mailbox`, as in
    // `parse_in`.
    if parts.mailbox.as_deref().or(mailbox) != Some(DRAFTS_MAILBOX) {
        return None;
    }
    let refused =
        crate::selector::parse_in(selector, Namespace::Received, account, mailbox).err()?;
    let draft = Selector::new(
        parts.account.as_deref().unwrap_or(account),
        DRAFTS_MAILBOX,
        parts.key,
    );
    Some((format!("{refused:#}"), draft))
}

/// The `result` of `message.attachments` for a stored row: its parts in
/// reading order, each with the `part` that materialises it
/// ([`crate::read_cmd::attachment_listing`], PERSO-222).
///
/// The address is [`address`]'s, so the refusals are `message.get`'s, and the
/// selector is the one `message.get` answers for the same row. A message with
/// no part is an empty list: saying so is the client's.
pub(super) fn attachments(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    super::account::ready_account(accounts, &name)?;
    let store = read_store(&crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let row = address(params, &store, &name)?;
    let parts = crate::read_cmd::stored_attachments(&store, row.id).map_err(|e| {
        internal(format!(
            "reading the attachments of {name}:{}/{}: {e:#}",
            row.mailbox, row.uid
        ))
    })?;
    let selector = crate::selector::of_row(&store, &name, &row).map_err(|e| {
        internal(format!(
            "reading the copies of {name}:{}/{}: {e:#}",
            row.mailbox, row.uid
        ))
    })?;
    attachment_answer(&name, selector.to_string(), &parts)
}

/// The `message.attachments` answer over `parts`, a message's parts in stored
/// order.
pub(super) fn attachment_answer(
    account: &str,
    selector: String,
    parts: &[crate::read_cmd::ShownAttachment],
) -> Result<Value, RpcError> {
    let listing = mp_protocol::attachment::MessageAttachments {
        account: account.to_string(),
        selector,
        attachments: crate::read_cmd::attachment_listing(parts),
    };
    serde_json::to_value(&listing)
        .map_err(|e| internal(format!("serialising the attachments of {account}: {e}")))
}

/// The row `id`, `row_id` or `selector` names: exactly one of them, always.
///
/// None is a caller who forgot and more than one is a caller who may disagree
/// with themselves, so both are `-32602`. So is every way of naming nothing: an
/// unknown uid, a malformed id, a mailbox the account does not have and a
/// selector that resolves to no message are all the caller's parameter being
/// wrong rather than the store failing.
///
/// `row_id` is the `id` a `message.list` row carries, which is what a client
/// holding a listed row already has (P5-U4): the TUI's preview names the row it
/// is on by `messages.id` and nothing else, and resolving it back through
/// `"<mailbox>/<uid>"` would make the client carry a second identity for the
/// same row and re-derive it on every cursor move.
pub(super) fn address(
    params: &Value,
    store: &Store,
    account: &str,
) -> Result<MessageRow, RpcError> {
    let addressed = |key: &str| !matches!(params.get(key), None | Some(Value::Null));
    if addressed("row_id") {
        if addressed("id") || addressed("selector") {
            return Err(invalid_params(
                "row_id, id and selector are three addresses; send exactly one",
            ));
        }
        let row_id = params
            .get("row_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid_params("row_id is a messages.id, which is an integer"))?;
        return read::find_by_id(store, row_id)
            .map_err(|e| internal(format!("reading message {row_id}: {e:#}")))?
            .ok_or_else(|| {
                invalid_params(format!("{account} holds no message with row id {row_id}"))
            });
    }
    match (addressed("id"), addressed("selector")) {
        (true, true) => Err(invalid_params(
            "id and selector are two addresses; send exactly one",
        )),
        (false, false) => Err(invalid_params(
            "a message is addressed by id, by row_id or by selector; send exactly one",
        )),
        (true, false) => {
            let (mailbox, uid) = message_param(params)?;
            let id = read::find_row_by_uid(store, account, &mailbox, uid)
                .map_err(|e| internal(format!("looking up {account}:{mailbox}/{uid}: {e:#}")))?
                .ok_or_else(|| {
                    invalid_params(format!("{account} holds no message {mailbox}/{uid}"))
                })?;
            read::find_by_id(store, id)
                .map_err(|e| internal(format!("reading message {id}: {e:#}")))?
                .ok_or_else(|| {
                    invalid_params(format!("{account} holds no message {mailbox}/{uid}"))
                })
        }
        (false, true) => {
            // The grammar `mp mail show` takes from a user, resolved the way
            // `resolve_received_arg` resolves it, with `mailbox` narrowing it
            // exactly as `mp mail show --mailbox` does. The refusals are that
            // resolution's own sentences, so a routed `mp mail show` reports what the
            // pre-daemon one reported.
            let selector = string_param(params, "selector")?;
            let mailbox = params.get("mailbox").and_then(Value::as_str);
            let query = crate::selector::parse_in(&selector, Namespace::Received, account, mailbox)
                .map_err(|e| invalid_params(format!("{e:#}")))?;
            crate::selector::resolve_received(store, &query)
                .map(|(row, _)| row)
                .map_err(|e| invalid_params(format!("{e:#}")))
        }
    }
}

/// The `result` of `message.thread`: the conversation the addressed message
/// belongs to, oldest first (`LST-10`, #0126).
///
/// The grouping is [`read::thread_messages`]'s, which is the set of rows ingest
/// gave the same `thread_id`: decided once at ingest and read back off the
/// `messages_thread` index rather than recomputed from headers here. A message ingest
/// assigned no thread to is the root of its own, so the id falls back to its
/// own `Message-ID`, and the answer is that message alone.
///
/// A row type of its own rather than [`to_json`]'s: a listing names its mailbox
/// once and every row of it is in that mailbox, while a conversation holds the
/// Inbox copy and the archived original side by side, so each row says which
/// mailbox it is in. It carries what the overlay and an expanded conversation
/// row use - the `selector` `y` copies, but no `uid`, no recipients, and no
/// `date_sort`, because the daemon orders the conversation and a client that
/// re-sorted it would be inventing an order of its own.
///
/// `current` is decided on the `Message-ID` rather than on the row id, because
/// the fold keeps the first copy its order yields: the surviving row for the
/// addressed message can carry an `id` the call did not name, and a client
/// computing the flag from what it asked about would mark nothing.
///
/// `own` is decided on the `From:` address against the account's
/// ([`AccountConfig::sends_as`], PERSO-179) rather than on the mailbox, so a
/// copy of a note to self in the Inbox is the user's as much as its Sent copy.
///
/// `prefer_mailbox` and `include_drafts` make the answer the expansion of a
/// conversation row (#0142): the fold keeps the copy in the preferred mailbox,
/// and the drafts that answer or forward a member join it ([`join_drafts`]).
///
/// A drafts selector is refused as `message.get` refuses it, after the account
/// check and before the store check ([`drafts_selector`], PERSO-316),
/// but without `message.get`'s hint: reading the draft is not its
/// conversation, which is what a caller of this method asked for, and no
/// command offers a draft's conversation to point to instead.
pub fn thread(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    super::account::configured_account(accounts, &name)?;
    if let Some((refused, _)) = drafts_selector(params, &name) {
        return Err(invalid_params(refused));
    }
    let account = super::account::ready_account(accounts, &name)?;
    // The two parameters of the conversation list's expansion (#0142). Absent,
    // the answer is the one before them, byte for byte: the fold keeps the
    // first copy and no draft joins.
    let prefer = opt_string_param(params, "prefer_mailbox")?
        .map(|wanted| resolve_mailbox(account, &wanted))
        .transpose()?;
    let include_drafts = flag_param(params, "include_drafts", false)?;

    let store = read_store(&crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let row = address(params, &store, &name)?;
    let thread_id = row
        .thread_id
        .clone()
        .unwrap_or_else(|| row.message_id.clone());
    let mut rows = read::thread_messages_preferring(&store, &name, &thread_id, prefer.as_deref())
        .map_err(|e| {
        internal(format!(
            "folding the conversation {thread_id} of {name}: {e:#}"
        ))
    })?;
    // The addressed message is always in its own conversation. The fold reads
    // the `thread_id` column, so a row ingest left `NULL` there matches
    // nothing and would answer an empty array, which is the different claim
    // that the store holds not even the message that was addressed.
    if rows.is_empty() {
        rows.push((row.clone(), None));
    }
    // The fold keeps one copy per Message-ID, so a member's twin is asked of
    // the store (PERSO-244).
    let twins = read::twins_of(&store, &name, rows.iter().map(|(member, _)| member))
        .map_err(|e| internal(format!("the twins of {thread_id} in {name}: {e:#}")))?;
    let marks = NoteMarks::load(&super::super::notes::path());

    let mut members: Vec<(Option<i64>, ThreadMessage)> = rows
        .iter()
        .map(|(member, stamped)| {
            let flags = member.flags();
            let message = ThreadMessage {
                id: member.id,
                mailbox: member.mailbox.clone(),
                message_id: member.message_id.clone(),
                from: member.from.clone().unwrap_or_default(),
                // The account's address, or the Sent mailbox, which holds
                // what the user sent from an alias or a former address too.
                own: member
                    .from
                    .as_deref()
                    .is_some_and(|from| account.sends_as(from))
                    || member.mailbox == "sent",
                date_display: member.date_display.clone().unwrap_or_default(),
                flags: mp_protocol::listing::MessageFlags {
                    seen: flags.seen,
                    answered: flags.answered,
                    forwarded: flags.forwarded,
                    flagged: flags.flagged,
                },
                has_attachments: member.has_attachments,
                current: member.message_id == row.message_id,
                draft_id: None,
                selector: Selector::for_listed(&name, member, &twins).to_string(),
                path: None,
                note: marks.of_message(&name, member),
            };
            (*stamped, message)
        })
        .collect();
    if include_drafts {
        let ids: std::collections::HashSet<&str> = rows
            .iter()
            .map(|(member, _)| member.message_id.as_str())
            .collect();
        join_drafts(&store, account, &ids, &marks, &mut members)?;
    }

    let listing = ThreadListing {
        account: name.clone(),
        thread_id,
        // The opened message's own subject, `""` when it carried none: the
        // overlay's title renders its own placeholder and the wire invents
        // none.
        subject: row.subject.clone().unwrap_or_default(),
        messages: members.into_iter().map(|(_, message)| message).collect(),
    };
    serde_json::to_value(&listing)
        .map_err(|e| internal(format!("serialising the conversation of {name}: {e}")))
}

/// Put the drafts that answer or forward one of `ids` among `members`, each
/// after every member whose `date_sort` is not later than the draft's
/// creation time ([`crate::draft::created_at`], #0142), so an edit never
/// moves a draft past a message that arrived after it was written.
///
/// `members` is oldest first by `date_sort`, `NULL` first, so the place is a
/// partition point; drafts created in one second are ordered by id. A draft
/// member is drawn from the index: its id, `mailbox: "drafts"`, no
/// `Message-ID` of its own yet, the account's address as its sender (so it is
/// `own`), and the frontmatter `date` as its date.
fn join_drafts(
    store: &Store,
    account: &AccountConfig,
    ids: &std::collections::HashSet<&str>,
    marks: &NoteMarks,
    members: &mut Vec<(Option<i64>, ThreadMessage)>,
) -> Result<(), RpcError> {
    let name = &account.name;
    let drafts: Vec<crate::store::drafts::LinkedDraft> = crate::store::drafts::linked(store, name)
        .map_err(|e| internal(format!("reading the drafts index of {name}: {e:#}")))?
        .into_iter()
        .filter(|draft| ids.contains(draft.source.as_str()))
        .collect();
    let created = |draft: &crate::store::drafts::LinkedDraft| {
        let file_name = std::path::Path::new(&draft.path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        crate::draft::created_at(draft.date.as_deref(), &file_name, draft.mtime)
    };
    let mut drafts: Vec<(i64, crate::store::drafts::LinkedDraft)> = drafts
        .into_iter()
        .map(|draft| (created(&draft), draft))
        .collect();
    drafts.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
    for (created, draft) in drafts {
        let at = members.partition_point(|(stamped, _)| *stamped <= Some(created));
        let member = ThreadMessage {
            id: 0,
            mailbox: DRAFTS_MAILBOX.to_string(),
            message_id: String::new(),
            from: account.default_from.clone(),
            own: true,
            date_display: draft.date.unwrap_or_default(),
            flags: mp_protocol::listing::MessageFlags::default(),
            has_attachments: false,
            current: false,
            selector: Selector::for_draft(name, &draft.id).to_string(),
            path: Some(draft.path),
            note: marks.of_draft(name, &draft.id),
            draft_id: Some(draft.id),
        };
        members.insert(at, (Some(created), member));
    }
    Ok(())
}

/// The field filters `message.search` and `message.search_server` take beside
/// `query`, which are `mp mail search`'s flags under their wire names.
///
/// `body_query` is the wire name of `--body`: `body` is already the "send me
/// the bodies" switch, and one key may not mean two things.
pub(super) fn search_flags(params: &Value) -> Result<crate::search::Flags, RpcError> {
    Ok(crate::search::Flags {
        from: opt_string_param(params, "from")?,
        to: opt_string_param(params, "to")?,
        cc: opt_string_param(params, "cc")?,
        subject: opt_string_param(params, "subject")?,
        body: opt_string_param(params, "body_query")?,
        filename: opt_string_param(params, "filename")?,
        has_attachment: flag_param(params, "has_attachment", false)?,
        after: opt_string_param(params, "after")?,
        before: opt_string_param(params, "before")?,
    })
}

/// The `order` `message.search` and `message.search_server` take (PERSO-273):
/// `newest`, `oldest` or `relevance`, newest when absent or `null`.
pub(super) fn search_order(params: &Value) -> Result<mp_protocol::listing::SearchOrder, RpcError> {
    match params.get("order") {
        None | Some(Value::Null) => Ok(mp_protocol::listing::SearchOrder::default()),
        Some(Value::String(order)) => order.parse().map_err(invalid_params),
        Some(_) => Err(invalid_params("order is one of newest, oldest, relevance")),
    }
}

/// The wire names of [`search_flags`], for a method's own parameter list.
pub(super) const SEARCH_FLAG_PARAMS: [&str; 9] = [
    "from",
    "to",
    "cc",
    "subject",
    "body_query",
    "filename",
    "has_attachment",
    "after",
    "before",
];

/// The `result` of `message.search`: the hits of the local index, in the
/// `order` asked for, newest first when it names none (PERSO-273).
///
/// The params mirror `mp mail search --local`'s flags and the query is built with
/// [`crate::search::from_cli`], so one parser serves every backend and the
/// client sends what the user typed. A query the search layer cannot use is
/// `-32602`, not `-32603`: the parameter is wrong, not the store.
pub fn search(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(accounts, &name)?;
    let query = string_param(params, "query")?;
    let ast = crate::search::from_cli(&query, &search_flags(params)?).map_err(invalid_params)?;

    // `--mailbox` first, then the query's own `in:` directive, which is the
    // precedence `mp mail search` applies.
    let wanted = opt_string_param(params, "mailbox")?.or_else(|| ast.in_mailbox.clone());
    let mailbox = match wanted {
        Some(wanted) => Some(resolve_mailbox(account, &wanted)?),
        None => None,
    };
    // Absent means every hit, spelled as a number the store binds rather than
    // as a sentinel the SQL would have to know about.
    let limit = limit_param(params)?.unwrap_or(i64::MAX as usize);
    let order = search_order(params)?;

    let store = read_store(&crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let hits =
        crate::store::search::search_ast(&store, &name, &ast, mailbox.as_deref(), limit, order)
            .map_err(|e| invalid_params(format!("{e:#}")))?;

    let wants_body = flag_param(params, "body", false)?;
    let blobs = BlobStore::new(crate::config::blobs_dir(&name));
    // A hit's twin need not match, or be within the limit (PERSO-244).
    let twins = read::twins_of(&store, &name, hits.iter().map(|hit| &hit.row))
        .map_err(|e| internal(format!("the twins of the hits in {name}: {e:#}")))?;
    let marks = NoteMarks::load(&super::super::notes::path());
    let hits: Vec<Value> = hits
        .iter()
        .map(|hit| {
            // A listing row plus the mailbox it was found in, which is what
            // `Selector::for_listed` needs to render the line.
            let mut wire = to_json(&name, &hit.row, &twins, marks.of_message(&name, &hit.row));
            wire["mailbox"] = json!(hit.row.mailbox);
            if wants_body {
                // The body as every surface reads it (PERSO-291): the
                // search overlay's preview and `mp mail search --local --full`.
                wire["body"] = json!(read::load_body(&store, &blobs, hit.row.id)
                    .map(|body| mp_core::body::for_reading(&body)));
            }
            wire
        })
        .collect();
    Ok(json!({"account": name, "query": query, "order": order, "hits": hits}))
}

// ---------------------------------------------------------------------------
// The invitation reads (P5-U10)
// ---------------------------------------------------------------------------

/// The two invitation reads, in method-name order and in an array of their own
/// for the reason [`MESSAGE_QUEUE_METHOD_SPECS`] is one: the arrays above are
/// pinned by tests written about the slices that created them.
///
/// ```text
/// message.ics    {account, id|row_id|selector, mailbox?}
///                    -> {account, row_id, ics: <base64>|null}
/// message.invite {account, id|row_id|selector, mailbox?}
///                    -> {account, row_id, event: EventFrontmatter|null}
/// ```
///
/// Two methods rather than one with a projection, because they answer two
/// questions about one row and only one of them is a fold: `message.ics` hands
/// out the row's raw `invite.ics` blob, which is what an RSVP reply is built
/// from, and `message.invite` hands out the *card*, the payload with the
/// account's REPLY rows and its cancellation chain folded onto it (#0031).
///
/// Both are queries and both answer `null` rather than refusing when the row
/// carries no invitation: a non-invite is the ordinary case, not an error, and
/// the preview shows no card for it exactly as it always did.
///
/// The blob travels base64-encoded, in the standard alphabet with padding: an
/// ics payload is text in practice but is a byte blob on the wire (#0038 item
/// 6 stores it as one), and a JSON string cannot carry a byte that is not
/// valid UTF-8.
pub const MESSAGE_INVITE_METHOD_SPECS: [MethodSpec; 2] = [
    MethodSpec::new("message.ics", MethodKind::Query, 1),
    MethodSpec::new("message.invite", MethodKind::Query, 1),
];

/// One of the two, selected by its own [`MethodSpec`].
pub struct MessageInviteMethod {
    /// Which of [`MESSAGE_INVITE_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload is visible to the next call.
    pub config: Arc<super::super::config::ConfigStore>,
}

impl Method for MessageInviteMethod {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let accounts = self.config.accounts();
            let folded = self.spec.name == "message.invite";
            let mut answer = invite(&params, &accounts, folded).map_err(DomainError::from)?;
            if folded {
                server_event(&mut answer, &accounts).await;
            }
            Ok(Outcome::query(answer))
        })
    }
}

/// Register the two invitation reads on `dispatcher`.
pub fn register_invites(
    dispatcher: &mut Dispatcher,
    config: Arc<super::super::config::ConfigStore>,
) {
    for spec in MESSAGE_INVITE_METHOD_SPECS {
        dispatcher.register(Arc::new(MessageInviteMethod {
            spec,
            config: Arc::clone(&config),
        }));
    }
}

/// Add `event_id` to a `message.invite` answer of an account with a calendar
/// backend (PERSO-200): the server event the invitation mail stands for, which
/// the invite card answers through `event.respond`, or `null` when the server
/// names none. An account without a backend gets no key, so its answer is the
/// one it always was.
async fn server_event(answer: &mut Value, accounts: &[AccountConfig]) {
    let Some(account) = answer["account"]
        .as_str()
        .and_then(|name| accounts.iter().find(|account| account.name == name))
    else {
        return;
    };
    if !crate::calendar_backend::has_backend(account) {
        return;
    }
    let event_id = match (answer["event"].is_null(), answer["row_id"].as_i64()) {
        (false, Some(row_id)) => {
            let account = account.clone();
            super::super::runtime::account::off_thread(
                "the invitation's event lookup",
                move || async move { crate::calendar_sync::invite_event(&account, row_id).await },
            )
            .await
            .unwrap_or_else(|e| {
                log::warn!("[calendar] {e:#}");
                None
            })
        }
        _ => None,
    };
    answer["event_id"] = event_id.map_or(Value::Null, Value::String);
}

/// The `result` of `message.invite` (`folded`) and of `message.ics`.
pub fn invite(params: &Value, accounts: &[AccountConfig], folded: bool) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(accounts, &name)?;
    let self_address = crate::parse::extract_email_address(&account.default_from);

    let store = read_store(&crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let row = address(params, &store, &name)?;
    let blobs = BlobStore::for_account(&name);

    if folded {
        let event =
            crate::reconcile::event_for_message(&store, &blobs, &name, row.id, &self_address);
        let event = match event {
            Some(event) => serde_json::to_value(event)
                .map_err(|e| internal(format!("serialising the invitation of {name}: {e}")))?,
            None => Value::Null,
        };
        return Ok(json!({"account": name, "row_id": row.id, "event": event}));
    }

    let ics = read::load_invite_ics(&store, &blobs, row.id)
        .map(|bytes| Value::String(BASE64.encode(bytes)))
        .unwrap_or(Value::Null);
    Ok(json!({"account": name, "row_id": row.id, "ics": ics}))
}

// ---------------------------------------------------------------------------
// The mutations
// ---------------------------------------------------------------------------

/// The mailbox an archive moves a message into, the role id `mp mail archive` has
/// always moved to. Named here rather than imported from the binary, because
/// the daemon is the process that performs the move from P4-U8 on.
const ARCHIVE_MAILBOX: &str = "archive";

/// The two mutations, in method-name order.
///
/// Two methods rather than two flavours of one: archiving moves a row and owes
/// the server a `Move`, deleting drops a row and owes it a `Delete`, and only
/// the first has anything to roll back when the server refuses.
///
/// Both are `Command`: each moves the daemon's revision and invalidates
/// `message:<account>/<mailbox>/<uid>`. Both are `Durable`, which is the whole
/// reason they are not `ClientScoped`: the pre-daemon commands commit the row
/// change and the owed server op in one transaction and then drain that op
/// synchronously (`pending_ops::run_and_settle`, #0039), and a drain torn down
/// because the calling socket went away would leave the op queued while its
/// caller was told nothing.
pub const MESSAGE_MUTATION_METHOD_SPECS: [MethodSpec; 2] = [
    MethodSpec::new("message.archive", MethodKind::Command, 1),
    MethodSpec::new("message.delete", MethodKind::Command, 1),
];

/// The three mutations a client drives from a list row, in method-name order
/// (P5-U6, `docs/parity-matrix.md` MSG-03/04/05).
///
/// An array of their own rather than three more entries in
/// [`MESSAGE_MUTATION_METHOD_SPECS`], for the reason
/// [`MESSAGE_SERVER_METHOD_SPECS`] is one: that array is pinned at two by
/// `tests/daemon_mutation_slice.rs`, whose `MUTATION_METHODS` is the P4-U8
/// slice's own list and is checked at compile time. Growing it would edit a
/// pinned test to say something it was not written to say; these three are a
/// later slice and declare themselves separately.
///
/// All three are `Command`: each moves the revision and invalidates
/// `message:<account>/<mailbox>/<uid>`. All three are `Durable`, the same
/// reason the two above are: a caller that asked to settle its op may not have
/// the drain torn down because its socket went away.
pub const MESSAGE_QUEUE_METHOD_SPECS: [MethodSpec; 3] = [
    MethodSpec::new("message.move", MethodKind::Command, 1),
    MethodSpec::new("message.set_flag", MethodKind::Command, 1),
    MethodSpec::new("message.set_read", MethodKind::Command, 1),
];

/// One of the five, selected by its own [`MethodSpec`].
pub struct MessageMutationMethod {
    /// Which of [`MESSAGE_MUTATION_METHOD_SPECS`] or
    /// [`MESSAGE_QUEUE_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload is visible to the next call.
    pub config: Arc<super::super::config::ConfigStore>,
    /// The state whose revision a command reports.
    pub canonical: Arc<super::super::state::CanonicalState>,
    /// The account runtimes, so a queued mutation can ask the one serving its
    /// account for a drain (#0133).
    pub runtimes: Arc<super::super::server::RuntimeTable>,
}

impl Method for MessageMutationMethod {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let snapshot = self.config.snapshot();
            let kind = Kind::of(self.spec.name);
            // Read before `params` moves into the worker. A malformed `settle`
            // is refused inside `mutate`, so this never drains for one.
            let queued = params.get("settle").and_then(Value::as_bool) == Some(false);
            let account = params
                .get("account")
                .and_then(Value::as_str)
                .map(str::to_string);
            // On a blocking thread, because a [`Store`] is not `Sync` and this
            // method holds one across the drain's `await`: the local commit and
            // the server op are one unit, and splitting them to satisfy the
            // scheduler would be a change to what the command promises. The
            // drain's own I/O still runs on the daemon's runtime, through the
            // handle this thread blocks on.
            let runtimes = Arc::clone(&self.runtimes);
            let canonical = Arc::clone(&self.canonical);
            let done = tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current()
                    .block_on(mutate(&params, &snapshot, kind, &runtimes, &canonical))
            })
            .await;
            let (result, resource) = match done {
                Ok(result) => result.map_err(DomainError::from)?,
                Err(e) => {
                    return Err(DomainError::internal(format!(
                        "the mutation worker did not finish: {e}"
                    )))
                }
            };
            // The op is committed and owed; ask the account's runtime to drain
            // it once the burst this call may be part of goes quiet (#0133).
            // Only a request: the answer does not wait for the server.
            if queued {
                if let Some(runtime) = account.and_then(|name| self.runtimes.get(&name)) {
                    runtime.request_drain();
                }
            }
            Ok(Outcome::command(
                result,
                self.canonical.revision().get(),
                vec![ResourceId::new(resource)],
            ))
        })
    }
}

/// Register the five mutations on `dispatcher`.
pub fn register_mutations(
    dispatcher: &mut Dispatcher,
    config: Arc<super::super::config::ConfigStore>,
    canonical: Arc<super::super::state::CanonicalState>,
    runtimes: Arc<super::super::server::RuntimeTable>,
) {
    for spec in MESSAGE_MUTATION_METHOD_SPECS
        .into_iter()
        .chain(MESSAGE_QUEUE_METHOD_SPECS)
    {
        dispatcher.register(Arc::new(MessageMutationMethod {
            spec,
            config: Arc::clone(&config),
            canonical: Arc::clone(&canonical),
            runtimes: Arc::clone(&runtimes),
        }));
    }
}

/// Which of the five mutations a call is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Archive,
    Delete,
    Move,
    SetFlag,
    SetRead,
}

impl Kind {
    /// The kind a registered method name is. The fallthrough is `set_read`
    /// rather than a panic because only [`register_mutations`] mints these and
    /// it mints exactly the five names below.
    fn of(method: &str) -> Kind {
        match method {
            "message.archive" => Kind::Archive,
            "message.delete" => Kind::Delete,
            "message.move" => Kind::Move,
            "message.set_flag" => Kind::SetFlag,
            _ => Kind::SetRead,
        }
    }
}

/// The `result` of one of the five mutations, plus the resource the call
/// invalidated.
///
/// The order of the four steps is the pre-daemon command's, and it is the whole
/// safety property of this slice: resolve the account, resolve the message,
/// **resolve the backend**, and only then commit the row change and drain the
/// op it owes. An account with no credentials therefore refuses with the
/// secret store's own sentence and leaves the row exactly where it was, rather
/// than archiving it locally and queueing a move behind a password the user has
/// not entered yet.
///
/// # `settle`
///
/// That third step is what `settle: false` skips (P5-U6). It defaults to
/// `true`, which is `mp mail archive`'s blocking UX unchanged, and a client that
/// sends `false` gets the interactive contract instead: the row change and the
/// owed server op commit in one transaction (#0039), and the method asks the
/// account's runtime for a drain, which runs once the account's mutations have
/// been quiet for [`crate::daemon::runtime::drainer::DRAIN_DEBOUNCE`] (#0133);
/// a sync tick that comes first drains it at its head or tail instead. The TUI has never waited for a server on a keystroke - it is why
/// `u` over a thousand-message selection costs no network - and a mutation that
/// resolved credentials would also refuse outright on an account whose password
/// is not in the keyring yet, where the pre-daemon TUI wrote the local half and
/// carried on.
///
/// No credential is resolved on that path, which is deliberate: the drain
/// resolves one when it runs, and a client that queues has asked for exactly
/// that.
async fn mutate(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
    kind: Kind,
    runtimes: &super::super::server::RuntimeTable,
    canonical: &Arc<super::super::state::CanonicalState>,
) -> Result<(Value, String), RpcError> {
    mutate_with(
        params,
        snapshot,
        kind,
        runtimes,
        canonical,
        pending_ops::SETTLE_PATIENCE,
        |account| resolve_backend(snapshot, account),
    )
    .await
}

/// The live server a settled mutation runs its op on, or the secret store's
/// own refusal when the account's credentials cannot be loaded.
fn resolve_backend(
    snapshot: &super::super::config::Snapshot,
    account: &AccountConfig,
) -> Result<Backend, RpcError> {
    // Startup opened the secrets backend if a configuration had loaded; a
    // first run had none to select one from, so it opens here, as
    // `config.set_password` does. The opener is idempotent.
    if let Err(e) = crate::secrets::init(snapshot.config.secrets_backend) {
        return Err(credentials(&account.name, &anyhow::anyhow!("{e}")));
    }
    Backend::resolve(account).map_err(|e| credentials(&account.name, &e))
}

/// [`mutate`], with the server a settled op runs on resolved by `resolve`:
/// the seam a test drives the `settle: true` path through without a live
/// server (PERSO-242). `resolve` is called exactly where the live backend is
/// resolved, before the store is touched, and never for `settle: false`.
/// `patience` is how long the settle waits for the older ops on its message
/// while the account's turn is free ([`pending_ops::SETTLE_PATIENCE`] live).
/// `canonical` is where a refused settle announces the later ops on its
/// message it rolled back with its own ([`settle`]).
async fn mutate_with<E: OpExecutor>(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
    kind: Kind,
    runtimes: &super::super::server::RuntimeTable,
    canonical: &Arc<super::super::state::CanonicalState>,
    patience: std::time::Duration,
    resolve: impl FnOnce(&AccountConfig) -> Result<E, RpcError>,
) -> Result<(Value, String), RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(&snapshot.accounts, &name)?;

    // The new state, read before anything is opened: a caller who named none is
    // `-32602` over an untouched store.
    let destination = match kind {
        Kind::Archive => Some(ARCHIVE_MAILBOX.to_string()),
        Kind::Move => Some(destination_param(params, account)?),
        _ => None,
    };
    let read = match kind {
        Kind::SetRead => Some(bool_param(params, "read")?),
        _ => None,
    };
    let flagged = match kind {
        Kind::SetFlag => Some(bool_param(params, "flagged")?),
        _ => None,
    };
    let settle_owed = flag_param(params, "settle", true)?;

    let store = Store::open(crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let row = address(params, &store, &name)?;
    let selector = crate::selector::of_row(&store, &name, &row)
        .map_err(|e| {
            internal(format!(
                "reading the copies of {name}:{}/{}: {e:#}",
                row.mailbox, row.uid
            ))
        })?
        .to_string();
    // A move into the mailbox the message already sits in would owe the
    // server a MOVE onto itself, which mints a new UID on some servers for
    // nothing (PERSO-235). Refused before the backend, like every other
    // parameter the caller got wrong. The TUI picker and the desktop picker
    // outside a search leave the source mailbox out; the desktop picker over
    // search results, whose hits can come from several mailboxes, can offer a
    // hit's own mailbox and gets this refusal as a per-row failure.
    if kind == Kind::Move && destination.as_deref() == Some(row.mailbox.as_str()) {
        return Err(invalid_params(format!(
            "{selector} is already in {}",
            row.mailbox
        )));
    }
    let id = format!("{}/{}", row.mailbox, row.uid);
    let resource = format!("message:{name}/{}/{}", row.mailbox, row.uid);
    // The server folder behind each store key from the account's catalogue
    // (#0141), so a discovered folder and a role found on the server resolve
    // as a configured one does. Read on the store this request holds open,
    // never borrowed from the read pool: a pool that stayed busy would leave
    // the configured mailboxes alone to guess the folder the op names.
    let catalogue = crate::catalogue::Catalogue::from_store(&store, account);
    let source_server = catalogue.server_for_key(&row.mailbox);
    // The commit checks the row is still where this read found it, so an op
    // never names a folder a refusal took the message out of (PERSO-249).
    let source = crate::mutations::Mailbox {
        key: &row.mailbox,
        server: &source_server,
    };

    let backend = if settle_owed {
        Some(resolve(account)?)
    } else {
        None
    };
    let blobs = BlobStore::for_account(&name);
    let gone = || invalid_params(format!("{selector} is no longer in the store"));
    let rows = [row.id];
    // A settled op is committed `settling` under this scope, which keeps it
    // out of the drain a sync tick runs while the op is on the server: the
    // tick the move's own first change wakes would otherwise run it again
    // (PERSO-236). Opened before the commit and held past the settle.
    //
    // An op a caller that is gone left `settling` (a daemon killed mid-settle)
    // goes back to the drain first: once this scope is open no drain may
    // recover it, and a settle behind it on the same message would wait out
    // its whole patience for an op nobody runs (PERSO-241).
    if backend.is_some() {
        if let Err(e) = pending_ops::recover_orphaned_settles(&store, &name) {
            log::warn!("[pending_ops] could not hand back the orphaned settles of {name}: {e:#}");
        }
    }
    let settler = backend.map(|backend| (backend, pending_ops::SettleScope::open(&store)));
    let runner = settler
        .as_ref()
        .map_or(pending_ops::Runner::Drain, |(_, scope)| {
            pending_ops::Runner::Caller(scope)
        });

    // The place a deleted row had, read before the commit: the `remove` of a
    // `list.patch` names it, since the publisher no longer finds the row
    // (D3b). A moved row keeps its `ord`, which the publisher reads from it.
    let ord_before = match kind {
        Kind::Delete => crate::store::window::key_by_id(&store, row.id)
            .ok()
            .flatten()
            .map(|(date, id)| [date, id]),
        Kind::Move | Kind::Archive | Kind::SetRead | Kind::SetFlag => None,
    };
    // The conversation a deleted row leaves, read before the commit for the
    // same reason (D3h); a moved row keeps its key.
    let thread_before = match kind {
        Kind::Delete => super::super::list_patch::key_by_id(&store, row.id),
        Kind::Move | Kind::Archive | Kind::SetRead | Kind::SetFlag => None,
    };

    // Through the durable queue in every case, which is the one place a row
    // change and the [`crate::ops::ServerOp`] it owes are committed together
    // (#0039). On a server refusal `run_and_settle` rolls a move home and
    // propagates the error verbatim; a delete has nothing to roll back (the row
    // is gone and the server still holds the message), so the next sync
    // refetches the UID.
    // Counted from before the commit until its patch is published, so a
    // window read in between says it may hold this change (D3g).
    let change = super::super::list_patch::begin(canonical, &name);
    let (queued, result) = match kind {
        Kind::Archive | Kind::Move => {
            let destination = destination
                .as_deref()
                .expect("an archive and a move both name a mailbox");
            let dest_server = catalogue.server_for_key(destination);
            let dest = crate::mutations::Mailbox {
                key: destination,
                server: &dest_server,
            };
            let queued = crate::mutations::queue_move(&store, &name, &rows, source, dest, runner);
            let result = json!({
                "account": name,
                "id": id,
                "selector": selector,
                "mailbox": row.mailbox,
                "moved_to": {
                    "mailbox": destination,
                    // The canonical selector, its Message-ID without the
                    // angle brackets, which every other command prints and
                    // `mp <selector>` reads. It used to carry the stored
                    // Message-ID, brackets percent-encoded (PERSO-210).
                    "selector": Selector::new(
                        &name,
                        destination,
                        crate::selector::message_key(&row.message_id),
                    )
                    .to_string(),
                },
            });
            (queued, result)
        }
        Kind::Delete => {
            let queued =
                crate::mutations::queue_delete(&store, &blobs, &name, &rows, source, runner);
            let result = json!({
                "account": name,
                "id": id,
                "selector": selector,
                "mailbox": row.mailbox,
            });
            (queued, result)
        }
        Kind::SetRead => {
            let read = read.expect("message.set_read reads its new state");
            let queued =
                crate::mutations::queue_read_flag(&store, &name, &rows, read, source, runner);
            let result = json!({
                "account": name,
                "id": id,
                "selector": selector,
                "mailbox": row.mailbox,
                "read": read,
            });
            (queued, result)
        }
        Kind::SetFlag => {
            let flagged = flagged.expect("message.set_flag reads its new state");
            let queued =
                crate::mutations::queue_flag(&store, &name, &rows, flagged, source, runner);
            let result = json!({
                "account": name,
                "id": id,
                "selector": selector,
                "mailbox": row.mailbox,
                "flagged": flagged,
            });
            (queued, result)
        }
    };

    let Some(first) = queued.first() else {
        return Err(gone());
    };
    if let Some((mut backend, scope)) = settler {
        let ask_for_drain = || {
            if let Some(runtime) = runtimes.get(&name) {
                runtime.request_drain();
            }
        };
        // A tick holds the account's turn for its whole body, and no drain
        // runs until it ends: that wait spends none of the settle's patience.
        let turn_held = || runtimes.get(&name).is_some_and(|r| r.turn_held());
        // A refused login holds every queued op until the user acts
        // (PERSO-296): the settle does not wait for one then.
        let login_refused = || {
            crate::login_gate::Login::of_mail(account)
                .filter(crate::login_gate::is_refused)
                .map(|login| login.kind())
        };
        // The ops committed earlier on this message reach the server first
        // (PERSO-241): the settle waits for the drain it asks for here.
        let older = pending_ops::OlderOps::wait_for(patience, &ask_for_drain)
            .paused_while(&turn_held)
            .unless_login_refused(&login_refused);
        // The copy the delete op is aimed at, read before the settle discards
        // the op, so a refusal restores that copy and no other (PERSO-210).
        let delete_copy = match pending_ops::row_by_id(&store, first.op_id) {
            Ok(Some(pending_ops::PendingOp {
                op: crate::ops::ServerOp::Delete { copy, .. },
                ..
            })) => copy,
            _ => None,
        };
        let settled =
            pending_ops::run_and_settle(&store, &blobs, &scope, first.op_id, &mut backend, older)
                .await;
        drop(scope);
        // A drain that ran while this op was on the server held back the ops
        // queued after it on the same message (PERSO-236). They are owed now,
        // whether the op landed or was rolled back, and a drain is asked for
        // rather than left to the next tick.
        let waiting = pending_ops::counts(&store, &name).map_or(true, |(queued, _)| queued > 0);
        if waiting {
            ask_for_drain();
        }
        if settled.is_err() && kind == Kind::Delete {
            // A delete has no rollback: its row is gone though the server,
            // which refused it, still holds the message. The copy the delete
            // was aimed at is fetched back before the refusal is answered,
            // resolved as the executor resolved it, whatever its age (a quick
            // sync reaches only the newest UIDs of the mailbox) and whatever
            // other copies of the message the store holds (PERSO-210). Only a settle
            // the server refused: a refusal before the commit left the row
            // where it was.
            super::message_server::restore_deleted_row(
                snapshot,
                &name,
                &row.mailbox,
                row.uid,
                &row.message_id,
                delete_copy.as_ref(),
                canonical,
            )
            .await;
        }
        if let Err(e) = settled {
            let mut mailboxes = vec![row.mailbox.clone()];
            mailboxes.extend(destination.clone());
            return Err(refused(canonical, &name, &store, mailboxes, change, &e));
        }
    }
    // Announced once the row is where the call leaves it: after the commit
    // for a queued op, after the server took a settled one, and never for a
    // settle the server refused, whose rollback put the row back (PERSO-286).
    let changed = queued.iter().any(|q| q.changed);
    let departed: Vec<_> = queued.into_iter().filter_map(|q| q.departed).collect();
    super::super::runtime::publish::publish_departures(
        canonical,
        &name,
        &departed,
        destination.as_deref(),
    );
    // Read and published by the account's publisher once this call has
    // answered, in the order the calls hand their jobs over (D3b).
    // A flag write that left the flags as they were changes no row (Q2).
    let rows = if !changed {
        Vec::new()
    } else if departed.is_empty() && matches!(kind, Kind::SetRead | Kind::SetFlag) {
        vec![super::super::list_patch::Touched {
            id: row.id,
            message_id: row.message_id.clone(),
            mailbox: row.mailbox.clone(),
            ord: None,
            thread: None,
        }]
    } else {
        departed
            .iter()
            .map(|gone| super::super::list_patch::Touched {
                id: gone.id,
                message_id: gone.message_id.clone(),
                mailbox: gone.mailbox.clone(),
                ord: ord_before.filter(|_| gone.id == row.id),
                thread: thread_before.clone().filter(|_| gone.id == row.id),
            })
            .collect()
    };
    super::super::list_patch::enqueue(
        canonical,
        super::super::list_patch::Job {
            store: store.path().to_path_buf(),
            account: name.clone(),
            kind: match kind {
                Kind::SetRead | Kind::SetFlag => super::super::list_patch::JobKind::Update,
                Kind::Delete => super::super::list_patch::JobKind::Delete,
                Kind::Move | Kind::Archive => super::super::list_patch::JobKind::Move {
                    destination: destination.clone().unwrap_or_default(),
                },
            },
            rows,
            notes: super::super::notes::path(),
        },
        change,
    );
    Ok((result, resource))
}

/// `destination`, the mailbox a `message.move` moves into, resolved the way
/// every other mailbox parameter is.
///
/// Not `mailbox`: that key is already the *narrowing* of a selector address on
/// this method, and one key may not mean two things. Drafts is not a
/// destination, which [`resolve_mailbox`] already refuses for every caller.
fn destination_param(params: &Value, account: &AccountConfig) -> Result<String, RpcError> {
    let wanted = string_param(params, "destination")?;
    resolve_mailbox(account, &wanted)
}

/// A required boolean parameter, which is what the new state of a flag is.
fn bool_param(params: &Value, name: &str) -> Result<bool, RpcError> {
    match params.get(name) {
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(invalid_params(format!(
            "{name} is a required boolean: the state to set, not the state to toggle"
        ))),
    }
}

/// The answer to a settle the server refused: its error verbatim.
///
/// A refused move also rolls back the later ops on its message, which a
/// `settle: false` client queued and hears of only as the drain's failures
/// (PERSO-243). The error names them for the caller, and they are announced
/// to every client as `mutations.rolled_back`, as the drain announces the ops
/// it parks, so the TUI and the desktop warn and reload the rows they undid.
///
/// The refused op's own commit was undone too, and a window read between
/// that commit and the undo holds the row where the call had put it, which
/// no patch names: the op's `mailboxes` get a `reset`, which also publishes
/// its `change` (D3g).
fn refused(
    canonical: &Arc<super::super::state::CanonicalState>,
    account: &str,
    store: &Store,
    mailboxes: Vec<String>,
    change: super::super::list_patch::Unpublished,
    error: &anyhow::Error,
) -> RpcError {
    let undone = pending_ops::LaterOpsUndone::count_in(error);
    if undone > 0 {
        canonical.apply(super::super::state::Change::MutationsRolledBack(
            mp_protocol::events::MutationsRolledBack {
                account: account.to_string(),
                failed: undone as u64,
            },
        ));
        // Their calls patched the rows they changed; the undo put the rows
        // back where no caller names them.
        super::super::list_patch::enqueue_rolled_back(canonical, account, Some(change));
    } else {
        super::super::list_patch::enqueue(
            canonical,
            super::super::list_patch::Job {
                store: store.path().to_path_buf(),
                account: account.to_string(),
                kind: super::super::list_patch::JobKind::Reset { mailboxes },
                rows: Vec::new(),
                notes: super::super::notes::path(),
            },
            change,
        );
    }
    internal(format!("{error:#}"))
}

/// `-32603` for an account whose credentials cannot be loaded, carrying the
/// account so a client can act on it without reading English.
///
/// Not `-32005` and not `-32006`: the account is configured and its store is
/// readable, so either of those would contradict what `account.list` says about
/// the same account. Not `-32602` either: the caller's parameters were right.
/// Protocol 1 has no credentials code, and inventing one would take a
/// protocol-changelog entry without moving a single user-visible byte.
fn credentials(account: &str, error: &anyhow::Error) -> RpcError {
    RpcError {
        code: super::INTERNAL_ERROR,
        message: format!("{error}"),
        data: Some(json!({ "account": account })),
    }
}

// ---------------------------------------------------------------------------
// Materialised handles
// ---------------------------------------------------------------------------

/// The three handle methods, in method-name order.
///
/// The two materialisers are `ClientIntegration`, because the daemon prepares
/// the file and only the client's own process can open it; the release is a
/// `Query`, because it moves no revision and invalidates no resource, handles
/// being per-client scratch that appears in no snapshot. All three are
/// `Durable`: a viewer holding an open file may not lose it because the socket
/// that asked for it went away, and expiry is what ends a handle.
pub const MESSAGE_HANDLE_METHOD_SPECS: [MethodSpec; 3] = [
    MethodSpec::new(
        "message.materialise_attachment",
        MethodKind::ClientIntegration,
        1,
    ),
    MethodSpec::new("message.materialise_html", MethodKind::ClientIntegration, 1),
    MethodSpec::new("message.release_handle", MethodKind::Query, 1),
];

/// The Markdown rendition, in an array of its own (`RD-06`, #0126).
///
/// A fourth member of the family above in every way that matters - same result
/// shape, same handle directory, same ten-minute lifetime, same
/// `message.release_handle`, same `ANO-6` pin - and a separate array for the
/// reason [`MESSAGE_QUEUE_METHOD_SPECS`] is one: `tests/daemon_handles.rs`
/// pins [`MESSAGE_HANDLE_METHOD_SPECS`] at exactly the three names P3b-U12
/// shipped, and growing it would edit a pinned test to say something it was
/// not written to say.
///
/// `ClientIntegration` and `Durable`, as the two materialisers are: the daemon
/// prepares the file and only the client's own process can open it in
/// `$EDITOR`, and a viewer holding it open may not lose it because the socket
/// that asked for it went away.
pub const MESSAGE_MARKDOWN_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    "message.materialise_markdown",
    MethodKind::ClientIntegration,
    1,
)];

/// One of the four, selected by its own [`MethodSpec`].
///
/// One type for four methods because they share every dependency and differ
/// only in which of the bodies below they run; the dispatcher registers four
/// instances, so each still declares itself separately.
pub struct MessageHandleMethod {
    /// Which of [`MESSAGE_HANDLE_METHOD_SPECS`] or
    /// [`MESSAGE_MARKDOWN_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload is visible to the next call.
    pub config: Arc<super::super::config::ConfigStore>,
    /// The daemon's one handle table, shared with the sweep that reads its pins.
    pub handles: Arc<HandleTable>,
    /// The server copies downloaded lately: a hit's parts and view are cut
    /// from one download.
    pub copies: Arc<ServerCopies>,
}

impl Method for MessageHandleMethod {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            // The lazy reaper: every call collects what expired since the last
            // one, so an expired handle is unreleasable and its scratch is gone
            // without a periodic tick to be late.
            reap(&self.handles, Utc::now());
            // Read per call, so a `config.reload` reaches the next rendition
            // (PERSO-352).
            let remote_images = self.config.snapshot().config.reader.remote_images;
            let result = match self.spec.name {
                // A server-search hit with no row: its parts and its view come
                // from the server's copy (`super::message_eml`).
                "message.materialise_attachment" | "message.materialise_markdown"
                    if super::message_eml::addresses_hit(&params) =>
                {
                    let kind = if self.spec.name == "message.materialise_markdown" {
                        HandleKind::Markdown
                    } else {
                        HandleKind::Attachment
                    };
                    let server = super::message_eml::ServerLeg {
                        secrets: self.config.snapshot().config.secrets_backend,
                        copies: &self.copies,
                    };
                    super::message_eml::materialise_hit(
                        &params,
                        &self.config.accounts(),
                        server,
                        &self.handles,
                        kind,
                    )
                    .await
                }
                // A stored row's rendition reads it from the read pool, whose
                // wait for a busy pool would hold the runtime's thread.
                name @ ("message.materialise_attachment"
                | "message.materialise_html"
                | "message.materialise_markdown") => {
                    let kind = match name {
                        "message.materialise_attachment" => HandleKind::Attachment,
                        "message.materialise_html" => HandleKind::Html,
                        _ => HandleKind::Markdown,
                    };
                    let accounts = self.config.accounts();
                    let handles = Arc::clone(&self.handles);
                    super::read_off_thread(name, move || {
                        materialise(&params, &accounts, &handles, kind, remote_images)
                    })
                    .await
                }
                _ => release_handle(&params, &self.handles),
            };
            result.map(Outcome::query).map_err(DomainError::from)
        })
    }
}

/// Register the four handle methods on `dispatcher`.
pub fn register_handles(
    dispatcher: &mut Dispatcher,
    config: Arc<super::super::config::ConfigStore>,
    handles: Arc<HandleTable>,
    copies: Arc<ServerCopies>,
) {
    for spec in MESSAGE_HANDLE_METHOD_SPECS
        .into_iter()
        .chain(MESSAGE_MARKDOWN_METHOD_SPECS)
    {
        dispatcher.register(Arc::new(MessageHandleMethod {
            spec,
            config: Arc::clone(&config),
            handles: Arc::clone(&handles),
            copies: Arc::clone(&copies),
        }));
    }
}

/// The `result` of the two materialisers:
/// `{handle, path, name, bytes, expires_at}`.
///
/// The message is addressed the way [`get`] addresses one - `{id}` or
/// `{selector, mailbox?}` - which P4-U8 added beside the `{id}` form P3b-U12
/// shipped, because a client holding a selector cannot build
/// `"<mailbox>/<uid>"` out of a `ShownMessage` and re-listing the mailbox to
/// find the uid would be a second query to answer a question the daemon already
/// answers.
///
/// `remote_images` is `[reader] remote_images` of the live configuration,
/// which chooses the policy of the HTML rendition ([`html_rendition`]); the
/// other kinds carry no policy and ignore it.
pub(super) fn materialise(
    params: &Value,
    accounts: &[AccountConfig],
    handles: &HandleTable,
    kind: HandleKind,
    remote_images: bool,
) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    super::account::ready_account(accounts, &name)?;

    // The store is opened by path, as `message.list` opens it, and no engine
    // lock is taken: materialising is a read plus a write into the daemon's own
    // runtime directory, neither of which makes the daemon an account's engine.
    let store = read_store(&crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let blobs = BlobStore::new(crate::config::blobs_dir(&name));
    let row = address(params, &store, &name)?;

    let (filename, bytes, pinned) = match kind {
        HandleKind::Attachment => attachment_file(params, &store, &blobs, row.id)?,
        HandleKind::Html => html_file(&name, &store, &blobs, row.id, remote_images)?,
        HandleKind::Markdown => markdown_file(&store, &blobs, &row),
        // `message.materialise_eml` has a server leg and its own method
        // (`super::message_eml`); no instance of this one is registered for it.
        HandleKind::Eml => return Err(internal("the .eml export is message.materialise_eml's")),
    };
    let mode = match kind {
        // #0075's rule, moved to the daemon with the bytes: `$EDITOR` opens
        // the buffer read-only and says so, rather than letting someone
        // believe an edit reaches the message.
        HandleKind::Markdown => 0o444,
        _ => 0o644,
    };
    write_handle(handles, kind, &name, &filename, &bytes, &pinned, mode)
}

/// The store's own Markdown view of one message, and the blob it read.
///
/// [`read::render_markdown`] verbatim, which is the rendition `mp mail show` and
/// the pre-daemon `$EDITOR` view were both built from: YAML frontmatter folded
/// out of the `messages` row, then the stored plain text. It cannot fail - a
/// message with no readable body renders with an empty one, exactly as
/// `mp mail show` prints its "no text body" line for the same row - so a
/// bodyless message is a rendition and not a refusal.
///
/// The pinned blob is the row's own `body_blob`, so a retention sweep running
/// beside an open editor cannot evict the bytes the file was built from
/// (`ANO-6`), exactly as the html rendition pins its markup.
///
/// The name is the subject slugified, or `message-<row_id>.md` for a message
/// with no subject, so a user reading three open buffers can tell them apart.
fn markdown_file(
    store: &Store,
    blobs: &BlobStore,
    row: &MessageRow,
) -> (String, Vec<u8>, Vec<String>) {
    let rendition = read::render_markdown(store, blobs, row);
    let pinned = row.body_blob.iter().cloned().collect();
    (
        markdown_name(
            row.subject.as_deref().unwrap_or_default(),
            &format!("message-{}.md", row.id),
        ),
        rendition.into_bytes(),
        pinned,
    )
}

/// The file name of a Markdown rendition: the subject slugified, or
/// `fallback` (`message-<row_id>.md` for a row) when the slug is empty.
///
/// The row id is in the fallback rather than in every name because a subject
/// is what a user recognises; two messages sharing one subject collide on a
/// name and not on a path, since every handle owns its own directory.
pub(super) fn markdown_name(subject: &str, fallback: &str) -> String {
    let slug: String = subject
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug: String = crate::types::collapse_hyphens(&slug)
        .chars()
        .take(40)
        .collect();
    if slug.is_empty() {
        fallback.to_string()
    } else {
        format!("{slug}.md")
    }
}

/// `id`, which is `"<mailbox>/<uid>"`.
///
/// The last two thirds of the `message:<account>/<mailbox>/<uid>` resource, and
/// the store's own `UNIQUE (account, mailbox, uid)` key: a client composes it
/// from the mailbox it listed and the `uid` of the row it is holding. The row id
/// was the other candidate and is a rebuild away from meaning another message;
/// the `Message-ID` header was the third and is shared by the Inbox and Sent
/// copies of one message.
fn message_param(params: &Value) -> Result<(String, i64), RpcError> {
    let id = string_param(params, "id")?;
    let malformed = || invalid_params(format!("id {id:?} is not a \"<mailbox>/<uid>\" message id"));
    let (mailbox, uid) = id.rsplit_once('/').ok_or_else(malformed)?;
    let uid: i64 = uid.parse().map_err(|_| malformed())?;
    if mailbox.is_empty() {
        return Err(malformed());
    }
    Ok((mailbox.to_string(), uid))
}

/// The name, the bytes and the pinned blobs of one attachment.
///
/// `part` is a dense zero-based index into the message's user-facing attachment
/// list, which is [`read::attachments_for`]'s order with the iMIP sidecar
/// excluded: it is the index of the row a client is looking at, and addressing
/// by the store's raw `ordinal` would leak the hidden sidecar's position into a
/// list it is deliberately absent from. The list holds the inline images too
/// (PERSO-165), so an index does not move when the backfill classifies a row
/// while a client holds it.
fn attachment_file(
    params: &Value,
    store: &Store,
    blobs: &BlobStore,
    row: i64,
) -> Result<(String, Vec<u8>, Vec<String>), RpcError> {
    let part = params
        .get("part")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid_params("part is a required non-negative integer"))?;
    let attachments =
        read::attachments_for(store, row).map_err(|e| internal(format!("reading {row}: {e:#}")))?;
    let attachment = usize::try_from(part)
        .ok()
        .and_then(|part| attachments.get(part))
        .ok_or_else(|| {
            invalid_params(format!(
                "part {part} is not one of this message's {} attachments",
                attachments.len()
            ))
        })?;
    let bytes = read::read_blob(blobs, row, &attachment.hash).ok_or_else(|| {
        internal(format!(
            "the blob behind attachment {} is missing or unreadable",
            attachment.name
        ))
    })?;
    // The stored name is sanitised again here rather than trusted, the same rule
    // `read::materialise_attachments` applies: this is the seam that turns a
    // name a sender chose into a path.
    Ok((
        safe_filename(&crate::parse::sanitize_attachment_filename(
            &attachment.name,
        )),
        bytes,
        vec![attachment.hash.clone()],
    ))
}

/// The browser rendition of one message as the file `message.materialise_html`
/// writes, and the blobs it read.
///
/// The bytes are [`html_rendition`]'s, unchanged: this adds the file name and
/// nothing else, so the file and `message.html`'s inline string cannot drift.
fn html_file(
    account: &str,
    store: &Store,
    blobs: &BlobStore,
    row: i64,
    remote_images: bool,
) -> Result<(String, Vec<u8>, Vec<String>), RpcError> {
    let (rendition, pinned) = html_rendition(account, store, blobs, row, remote_images)?;
    Ok(("message.html".to_string(), rendition.into_bytes(), pinned))
}

/// The browser rendition of one message, and the blobs it read.
///
/// The rendition, not the raw markup: the charset and the CSP tag the TUI's `b`
/// binding injects before it hands a `file://` URL to a browser (#0037), and the
/// `cid:` inlining that makes the referenced parts visible without a message to
/// resolve them against. Serving unhardened markup through a new door would undo
/// that fix at the moment the GUI starts using it, which is why both doors,
/// the file of `message.materialise_html` and the string of `message.html`, are
/// built here and nowhere else.
///
/// `remote_images` is `[reader] remote_images` of the configuration live at
/// the call (PERSO-352): on, the CSP tag lets `https:` images load, and a
/// `config.reload` reaches the next rendition, since the cache keeps the
/// rendition before its CSP tag.
///
/// The pinned hashes matter only to a caller that holds the rendition past the
/// call, which is the file path's handle; the inline path drops them.
fn html_rendition(
    account: &str,
    store: &Store,
    blobs: &BlobStore,
    row: i64,
    remote_images: bool,
) -> Result<(String, Vec<String>), RpcError> {
    // The rendition comes out of the cache when the same blobs and inline
    // references made it last time (D4); the CSP below follows the live
    // configuration on every call.
    let (markup, pinned) = super::markup_cache::rendition_of_row(account, store, blobs, row);
    with_csp(markup, pinned, remote_images)
}

/// The rendition of `markup` under the CSP tag of `remote_images`, with the
/// hashes it was made from; the refusal [`html_rendition`] answers for a row
/// with no markup.
fn with_csp(
    markup: Option<String>,
    pinned: Vec<String>,
    remote_images: bool,
) -> Result<(String, Vec<String>), RpcError> {
    let markup = markup.ok_or_else(|| invalid_params(NO_MARKUP))?;
    let rendition = crate::parse::inject_csp_meta(&markup, remote_images);
    Ok((rendition, pinned))
}

/// The `result` of `message.html`: [`html_rendition`]'s string inline, with
/// no file and no handle (`mp_protocol::rendition`).
///
/// The message is addressed as [`get`] addresses one. A message with no
/// markup is `-32602`, the refusal `message.materialise_html` answers for the
/// same row. The rendition's blobs are not pinned: nothing outlives the call,
/// so there is nothing for a retention sweep to pull out from under.
///
/// `remote_images` is `[reader] remote_images` of the one configuration
/// snapshot the call read; the answer carries it beside the rendition written
/// under it, so a client serving the string under its own header applies the
/// policy the markup has (PERSO-386).
pub fn html(
    params: &Value,
    accounts: &[AccountConfig],
    remote_images: bool,
) -> Result<Value, RpcError> {
    rendition_or_row(params, accounts, remote_images)?.map_err(|_| invalid_params(NO_MARKUP))
}

/// The refusal [`html_rendition`] answers for a row with no markup.
const NO_MARKUP: &str = "this message carries no HTML to render";

/// [`html`] with a row that has no markup told apart from every other
/// refusal: `Ok(Err(row id))`.
fn rendition_or_row(
    params: &Value,
    accounts: &[AccountConfig],
    remote_images: bool,
) -> Result<Result<Value, i64>, RpcError> {
    let (name, store, row) = html_row(params, accounts)?;
    let blobs = BlobStore::new(crate::config::blobs_dir(&name));
    let rendition = html_rendition(&name, &store, &blobs, row, remote_images);
    html_answer(&name, row, rendition, remote_images)
}

/// [`rendition_or_row`] out of the markup cache alone, with no blob read and
/// no parse: `None` when the cache holds no current rendition of the row.
fn kept_rendition_or_row(
    params: &Value,
    accounts: &[AccountConfig],
    remote_images: bool,
) -> Result<Option<Result<Value, i64>>, RpcError> {
    let (name, store, row) = html_row(params, accounts)?;
    let Some((markup, pinned)) = super::markup_cache::kept_of_row(&name, &store, row) else {
        return Ok(None);
    };
    html_answer(
        &name,
        row,
        with_csp(markup, pinned, remote_images),
        remote_images,
    )
    .map(Some)
}

/// The account `message.html` names, its store and the id of the row it
/// addresses.
fn html_row(
    params: &Value,
    accounts: &[AccountConfig],
) -> Result<(String, crate::store::pool::Reader, i64), RpcError> {
    let name = string_param(params, "account")?;
    super::account::ready_account(accounts, &name)?;

    let store = read_store(&crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let row = address(params, &store, &name)?.id;
    Ok((name, store, row))
}

/// `message.html`'s answer for `row` out of its `rendition`, or the row id
/// when the row has no markup.
fn html_answer(
    name: &str,
    row: i64,
    rendition: Result<(String, Vec<String>), RpcError>,
    remote_images: bool,
) -> Result<Result<Value, i64>, RpcError> {
    match rendition {
        Ok((rendition, _pinned)) => inline_html(name, row, rendition, remote_images).map(Ok),
        Err(refusal) if refusal.message == NO_MARKUP => Ok(Err(row)),
        Err(refusal) => Err(refusal),
    }
}

/// `message.html` as the dispatcher runs it: [`html`], except that under
/// `text_fallback` a message with no markup answers its text, as
/// [`get`] reads it under the request's `body_limit`, rather than the
/// `-32602` refusal, so a reader opens a plain message in one request rather
/// than a refused one and a `message.get` (D4).
///
/// A rendition the markup cache keeps is answered on the calling task, as
/// a read of one row is. A row the cache does not hold is read and parsed on
/// the blocking pool, as the other long reads are: its raw message can be
/// megabytes, which would hold a runtime worker every connection shares.
async fn html_or_text(
    params: &Value,
    accounts: &[AccountConfig],
    remote_images: bool,
    leg: super::message_body::BodyLeg<'_>,
) -> Result<Value, RpcError> {
    use mp_protocol::rendition::{MessageHtml, MessageHtmlText};

    let text_fallback = flag_param(params, "text_fallback", false)?;
    let answer = match kept_rendition_or_row(params, accounts, remote_images)? {
        Some(answer) => answer,
        None => {
            let (params, accounts) = (params.clone(), accounts.to_vec());
            super::read_off_thread(mp_protocol::rendition::METHOD_MESSAGE_HTML, move || {
                rendition_or_row(&params, &accounts, remote_images)
            })
            .await?
        }
    };
    let row_id = match answer {
        Ok(answer) => return Ok(answer),
        Err(row_id) if text_fallback => row_id,
        Err(_) => return Err(invalid_params(NO_MARKUP)),
    };
    let name = string_param(params, "account")?;
    let mut read = json!({"account": name, "row_id": row_id});
    if let Some(limit) = params.get("body_limit") {
        read["body_limit"] = limit.clone();
    }
    let shown = get(&read, accounts, &[], leg).await?;
    let sentence = |key: &str| shown.get(key).and_then(Value::as_str).map(str::to_string);
    let answer = MessageHtml {
        account: name.clone(),
        row_id,
        html: String::new(),
        bytes: 0,
        remote_images,
        text: Some(MessageHtmlText {
            body: sentence("body"),
            body_truncated: shown.get("body_truncated") == Some(&Value::Bool(true)),
            body_pending: sentence("body_pending"),
            body_unavailable: sentence("body_unavailable"),
        }),
    };
    serde_json::to_value(answer)
        .map_err(|e| internal(format!("serialising the text of {name}: {e}")))
}

/// Wrap a rendition written under `remote_images` as `message.html`'s answer,
/// or refuse one over [`mp_protocol::rendition::MAX_INLINE_HTML_BYTES`].
///
/// The refusal is `frame_too_large` (`-32004`) rather than a code of its own:
/// the condition is the one that code names, an answer too large for the frame
/// it would travel in, measured against this method's own lower limit. Its
/// `data` is the `{limit, seen}` every `frame_too_large` carries plus
/// `fallback`, the method that serves the same bytes as a file, which is what
/// tells a client this refusal apart from one the transport made.
fn inline_html(
    account: &str,
    row_id: i64,
    rendition: String,
    remote_images: bool,
) -> Result<Value, RpcError> {
    use mp_protocol::rendition::{
        InlineHtmlRefusal, MessageHtml, HTML_FALLBACK_METHOD, MAX_INLINE_HTML_BYTES,
    };

    let bytes = rendition.len();
    if bytes > MAX_INLINE_HTML_BYTES {
        let data = InlineHtmlRefusal {
            limit: MAX_INLINE_HTML_BYTES as u64,
            seen: bytes as u64,
            fallback: HTML_FALLBACK_METHOD.to_string(),
        };
        return Err(RpcError {
            code: mp_protocol::ErrorCode::FrameTooLarge.code(),
            message: format!(
                "the HTML rendition is {bytes} bytes, over the {MAX_INLINE_HTML_BYTES}-byte \
                 inline limit; {HTML_FALLBACK_METHOD} serves it as a file"
            ),
            data: Some(
                serde_json::to_value(data)
                    .map_err(|e| internal(format!("serialising the inline-limit refusal: {e}")))?,
            ),
        });
    }
    let answer = MessageHtml {
        account: account.to_string(),
        row_id,
        bytes: bytes as u64,
        html: rendition,
        remote_images,
        text: None,
    };
    serde_json::to_value(answer)
        .map_err(|e| internal(format!("serialising the rendition of {account}: {e}")))
}

/// A sanitised name that is still a name: `.` and `..` are directory entries
/// every path has, and joining either would leave the handle's own directory.
pub(super) fn safe_filename(name: &str) -> String {
    match name {
        "." | ".." => "attachment.bin".to_string(),
        other => other.to_string(),
    }
}

/// Write one file into its own handle directory and record the handle.
///
/// The id is minted before the write because it names the directory; a write
/// that fails leaves no entry in the table and no directory on disk.
pub(super) fn write_handle(
    handles: &HandleTable,
    kind: HandleKind,
    account: &str,
    filename: &str,
    bytes: &[u8],
    pinned: &[String],
    mode: u32,
) -> Result<Value, RpcError> {
    let id = handles.mint_id();
    let dir = handle_dir(&id);
    let path = dir.join(filename);
    let written = (|| -> anyhow::Result<u64> {
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, Permissions::from_mode(0o700))?;
        fs::write(&path, bytes)?;
        let len = fs::metadata(&path)?.len();
        // Last, because a 0444 file cannot be written to: the mode is the
        // rendition's property and the write is what produces it.
        fs::set_permissions(&path, Permissions::from_mode(mode))?;
        Ok(len)
    })();
    let written = match written {
        Ok(written) => written,
        Err(e) => {
            remove_handle_dir(&id);
            return Err(internal(format!("materialising {}: {e:#}", path.display())));
        }
    };

    let handle =
        handles.materialise_with_id(id, kind, account, path.clone(), written, pinned, Utc::now());
    Ok(json!({
        "handle": handle.id.as_str(),
        "path": path.display().to_string(),
        // The sanitised file name, so a client builds its own destination
        // without parsing the daemon's path (P4-U8). The daemon never renames a
        // part: two parts sent under one name come back as two handles carrying
        // that one name, in two directories, and the `_1` rule that turns them
        // into two files belongs where the names become paths, in the client.
        "name": filename,
        // The length of the file, not the size of the backing blob: a rendition
        // grew by its CSP tag, and a client preallocating from this reads a file.
        "bytes": handle.bytes,
        "expires_at": handle.expires_at.to_rfc3339(),
    }))
}

/// The `result` of `message.release_handle`, which is `{}`.
///
/// An unknown, an already released and an expired handle are one answer,
/// `-32602`: all three mean "you are not holding that", and the daemon has no
/// reason to tell a client which of the three it did.
fn release_handle(params: &Value, handles: &HandleTable) -> Result<Value, RpcError> {
    let id = HandleId(string_param(params, "handle")?);
    if !handles.release(&id) {
        return Err(invalid_params(format!(
            "{} is not a live handle",
            id.as_str()
        )));
    }
    // Only ever a directory this daemon minted the name of, so the removal
    // cannot be steered by a caller's string.
    remove_handle_dir(&id);
    Ok(json!({}))
}

/// The dump's mailbox filter: a name, an array of names (the repeatable
/// `--mailbox`), or `null`/absent for every listable mailbox of the account.
fn mailbox_filter(params: &Value) -> Result<Vec<String>, RpcError> {
    let malformed =
        || invalid_params("mailbox is a name, an array of names, or null for every mailbox");
    match params.get("mailbox") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(name)) => Ok(vec![name.clone()]),
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| name.as_str().map(str::to_string).ok_or_else(malformed))
            .collect(),
        Some(_) => Err(malformed()),
    }
}

/// An optional boolean parameter, absent and `null` both meaning `default`.
fn flag_param(params: &Value, name: &str, default: bool) -> Result<bool, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(invalid_params(format!("{name} is a boolean"))),
    }
}

/// An optional string parameter, absent and `null` both meaning `None`.
fn opt_string_param(params: &Value, name: &str) -> Result<Option<String>, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid_params(format!("{name} is a string"))),
    }
}

/// `limit`, which is optional and unsigned; anything else is `-32602`.
pub(super) fn limit_param(params: &Value) -> Result<Option<usize>, RpcError> {
    match params.get("limit") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(|limit| Some(limit.min(usize::MAX as u64) as usize))
            .ok_or_else(|| {
                invalid_params("limit is a non-negative integer, or null for every message")
            }),
    }
}

/// The mailbox id behind what the caller asked for.
///
/// Role, slug or sidebar label, exactly as `mp mail list --mailbox` accepts
/// them, and the answer echoes the resolved id rather than the spelling. An
/// unknown one is `-32602` naming the mailboxes this account has, because the
/// caller asked for something that does not exist rather than for something the
/// daemon refuses.
///
/// A catalogue that could not be read is an error of its own, not an unknown
/// mailbox named against the configured mailboxes alone.
pub(super) fn resolve_mailbox(account: &AccountConfig, wanted: &str) -> Result<String, RpcError> {
    let catalogue = crate::catalogue::Catalogue::try_load(account)
        .map_err(|e| internal(format!("reading the mailboxes of {}: {e:#}", account.name)))?;
    resolve_in(account, &catalogue, wanted)
}

/// [`resolve_mailbox`] against a catalogue already in hand, which is the part
/// a test drives. The mailboxes are the sidebar's (#0141): the fixed rows and
/// every listed folder, matched by store key, then label, then server name
/// ([`mp_protocol::state::pick_mailbox`]).
pub(super) fn resolve_in(
    account: &AccountConfig,
    catalogue: &crate::catalogue::Catalogue,
    wanted: &str,
) -> Result<String, RpcError> {
    let mailboxes = listable(account, catalogue);
    pick_listable(account, &mailboxes, wanted).map(|hit| hit.slug.clone())
}

/// The mailboxes a listing can name: the sidebar's (#0141) but Drafts, whose
/// drafts are local files rather than `messages` rows.
pub(super) fn listable(
    account: &AccountConfig,
    catalogue: &crate::catalogue::Catalogue,
) -> Vec<crate::catalogue::SidebarRow> {
    crate::catalogue::sidebar(account, catalogue)
        .into_iter()
        .filter(|mailbox| mailbox.slug != DRAFTS_MAILBOX)
        .collect()
}

/// The one of `mailboxes` that `wanted` names, by store key, then label, then
/// server name ([`mp_protocol::state::pick_mailbox`]), or the refusal naming
/// every one it could have been.
pub(super) fn pick_listable<'a>(
    account: &AccountConfig,
    mailboxes: &'a [crate::catalogue::SidebarRow],
    wanted: &str,
) -> Result<&'a crate::catalogue::SidebarRow, RpcError> {
    if let Some(hit) =
        mp_protocol::state::pick_mailbox(mailboxes, wanted, crate::catalogue::SidebarRow::names)
    {
        return Ok(hit);
    }
    let known: Vec<&str> = mailboxes.iter().map(|m| m.slug.as_str()).collect();
    Err(invalid_params(format!(
        "'{wanted}' is not a mailbox of {} (known: {})",
        account.name,
        known.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountConfig {
        AccountConfig {
            name: "alpha".to_string(),
            ..Default::default()
        }
    }

    /// A role, a label and an unknown name, which is the error that names the
    /// alternatives.
    #[test]
    fn a_mailbox_resolves_by_role_or_by_label_and_never_to_drafts() {
        assert_eq!(resolve_mailbox(&account(), "inbox").unwrap(), "inbox");
        assert_eq!(resolve_mailbox(&account(), "Inbox").unwrap(), "inbox");
        let refused = resolve_mailbox(&account(), "drafts").expect_err("drafts is not listable");
        assert_eq!(refused.code, -32602);
        assert!(refused.message.contains("inbox"), "{}", refused.message);
    }

    /// #0141: a pinned extra called `Trash` beside Exchange's `Deleted Items`,
    /// which the server marks `\Trash` and the sidebar labels `Trash`. The
    /// name resolves to the extra's store key, not to the label that sorts
    /// first; the role folder stays reachable by its own key.
    #[test]
    fn an_extra_named_like_a_role_label_resolves_to_its_own_key() {
        use crate::catalogue::{Catalogue, ListedFolder};
        use crate::config::{MailboxMapping, MailboxesConfig};
        let account = AccountConfig {
            name: "tum".to_string(),
            mailboxes: MailboxesConfig {
                inbox: Some(MailboxMapping {
                    server: "INBOX".to_string(),
                }),
                extra: Some(vec![MailboxMapping {
                    server: "Trash".to_string(),
                }]),
                ..Default::default()
            },
            ..Default::default()
        };
        let listed = [
            ListedFolder::named("INBOX"),
            ListedFolder::named("Deleted Items").with_attributes(&["\\Trash"]),
            ListedFolder::named("Trash"),
        ];
        let catalogue = Catalogue::resolve(&account, &listed);
        assert_eq!(resolve_in(&account, &catalogue, "Trash").unwrap(), "Trash");
        assert_eq!(resolve_in(&account, &catalogue, "trash").unwrap(), "Trash");
        assert_eq!(
            resolve_in(&account, &catalogue, "deleted items").unwrap(),
            "Deleted Items"
        );
        assert_eq!(
            catalogue.find("trash").map(|f| f.server.as_str()),
            Some("Trash")
        );
    }

    /// A rendition at the inline limit is answered whole; one byte over it is
    /// `frame_too_large` naming the file path to fall back to.
    #[test]
    fn an_inline_rendition_over_the_limit_names_the_file_path() {
        use mp_protocol::rendition::{InlineHtmlRefusal, MessageHtml, MAX_INLINE_HTML_BYTES};

        let at_limit = "a".repeat(MAX_INLINE_HTML_BYTES);
        let answer =
            inline_html("alpha", 7, at_limit.clone(), false).expect("at the limit is inline");
        let answer: MessageHtml = serde_json::from_value(answer).expect("decodes");
        assert_eq!(answer.bytes, MAX_INLINE_HTML_BYTES as u64);
        assert_eq!(answer.row_id, 7);
        assert!(answer.html == at_limit);

        let over = "a".repeat(MAX_INLINE_HTML_BYTES + 1);
        let refused = inline_html("alpha", 7, over, false).expect_err("one byte over is refused");
        assert_eq!(refused.code, mp_protocol::ErrorCode::FrameTooLarge.code());
        let data: InlineHtmlRefusal =
            serde_json::from_value(refused.data.expect("carries data")).expect("decodes");
        assert_eq!(data.limit, MAX_INLINE_HTML_BYTES as u64);
        assert_eq!(data.seen, MAX_INLINE_HTML_BYTES as u64 + 1);
        assert_eq!(data.fallback, "message.materialise_html");
    }

    /// `null`, absent, `0` and a number are four different answers.
    #[test]
    fn the_limit_parameter_tells_null_from_zero() {
        assert_eq!(limit_param(&json!({})).unwrap(), None);
        assert_eq!(limit_param(&json!({"limit": null})).unwrap(), None);
        assert_eq!(limit_param(&json!({"limit": 0})).unwrap(), Some(0));
        assert_eq!(limit_param(&json!({"limit": 5})).unwrap(), Some(5));
        assert!(limit_param(&json!({"limit": "5"})).is_err());
        assert!(limit_param(&json!({"limit": -1})).is_err());
    }

    /// The fixture of `message.list` rows beside the `list.patch` rows of the
    /// same stored messages, in the order the listing answers them: the
    /// desktop builds a held row out of a patch row and checks it against
    /// these pairs (`clients/desktop/src/app/listPatch.test.ts`).
    const LIST_ROW_PAIRS: &str = "tests/fixtures/list_patch/list_row.pairs.json";

    /// Each row the desktop's reconstruction could get wrong: twins, a
    /// Message-ID the selector percent-encodes, one without angle brackets, a
    /// leap second, the epoch and an unparsable header both stamped `0`, an
    /// unstamped row with and without a header, a date before 1970.
    /// Regenerate the fixture after a change to either row with
    /// `MP_WRITE_LIST_ROW_PAIRS=1 cargo test --lib list_row_pairs`.
    #[test]
    fn list_row_pairs_fixture_is_what_the_daemon_answers() {
        type Seed<'a> = (i64, &'a str, Option<&'a str>, Option<i64>, &'a str, bool);
        let seeds: &[Seed] = &[
            (
                1,
                "<plain@example.com>",
                Some("Wed, 1 Jul 2026 09:00:00 +0200"),
                Some(1_782_889_200),
                "\\Seen",
                true,
            ),
            (
                7,
                "<twin@example.com>",
                Some("Tue, 30 Jun 2026 08:00:00 +0000"),
                Some(1_782_806_400),
                "",
                false,
            ),
            (
                9,
                "<twin@example.com>",
                Some("Tue, 30 Jun 2026 08:00:00 +0000"),
                Some(1_782_806_400),
                "\\Flagged",
                false,
            ),
            (
                3,
                "<a b/c+d%\u{e9}@example.com>",
                Some("Mon, 29 Jun 2026 10:00:00 +0000"),
                Some(1_782_727_200),
                "\\Answered $Forwarded",
                false,
            ),
            (
                4,
                " bare@example.com",
                Some("Sun, 28 Jun 2026 10:00:00 +0000"),
                Some(1_782_640_800),
                "\\Seen",
                false,
            ),
            (
                5,
                "<leap@example.com>",
                Some("Wed, 31 Dec 2025 23:59:60 +0000"),
                Some(1_767_225_599),
                "",
                false,
            ),
            (
                6,
                "<epoch@example.com>",
                Some("Thu, 1 Jan 1970 00:00:00 +0000"),
                Some(0),
                "",
                false,
            ),
            (
                8,
                "<zero@example.com>",
                Some("sometime last week"),
                Some(0),
                "",
                false,
            ),
            (
                10,
                "<undated@example.com>",
                Some("not a date"),
                None,
                "",
                false,
            ),
            (
                11,
                "<old@example.com>",
                Some("Mon, 1 Jan 1968 00:00:00 +0000"),
                Some(-63_158_400),
                "",
                false,
            ),
            (12, "<nodate@example.com>", None, None, "\\Seen", false),
        ];
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        for (uid, message_id, date, stamp, flags, attached) in seeds {
            store
                .conn()
                .execute(
                    "INSERT INTO messages (account, mailbox, uid, message_id, from_, to_, \
                     subject, date_sort, date_display, flags, has_attachments) \
                     VALUES ('work', 'inbox', ?1, ?2, 'Ivana <ivana@example.com>', \
                     'alice@example.com', ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![
                        uid,
                        message_id,
                        format!("Row {uid}"),
                        stamp,
                        date,
                        flags,
                        attached
                    ],
                )
                .unwrap();
        }
        let notes = dir.path().join("notes.md");
        let answer = ListRead {
            name: "work".to_string(),
            mailbox: "inbox".to_string(),
            limit: None,
            path: store.path().to_path_buf(),
            notes: notes.clone(),
        }
        .run()
        .unwrap();
        let (dated, _) = read::list_mailbox_dated(&store, "work", "inbox", None).unwrap();
        let twins = Twins::among(dated.iter().map(|(row, _)| row));
        let marks = NoteMarks::load(&notes);
        let listed = answer["messages"].as_array().unwrap();
        assert_eq!(listed.len(), seeds.len());
        let pairs: Vec<Value> = listed
            .iter()
            .zip(&dated)
            .map(|(list, row)| {
                let patch = super::super::super::list_patch::list_row("work", row, &twins, &marks);
                json!({"list": list, "patch": patch})
            })
            .collect();
        let fixture = json!({
            "account": "work",
            "mailbox": "inbox",
            "total": answer["total"],
            "pairs": pairs,
        });
        let text = serde_json::to_string_pretty(&fixture).unwrap() + "\n";
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(LIST_ROW_PAIRS);
        if std::env::var_os("MP_WRITE_LIST_ROW_PAIRS").is_some() {
            fs::write(&path, &text).unwrap();
        }
        assert!(
            fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()),
            "{LIST_ROW_PAIRS} is not what the daemon answers; regenerate it with \
             `MP_WRITE_LIST_ROW_PAIRS=1 cargo test --lib list_row_pairs`"
        );
    }

    /// The `json!` literal [`WireRow`] replaced, kept as the oracle it is
    /// checked against: the wire row of every listing before (perf) 2026-10-01.
    fn legacy_row(account: &str, row: &MessageRow) -> Value {
        let (_display, date_sort) = resolve_date(&row.date_display, &None, Path::new(""));
        let flags = row.flags();
        json!({
            "id": row.id,
            "uid": row.uid,
            "message_id": row.message_id,
            "from": row.from.clone().unwrap_or_default(),
            "to": row.to.clone().unwrap_or_default(),
            "cc": row.cc,
            "reply_to": row.reply_to,
            "bcc": row.bcc,
            "subject": row.subject.clone().unwrap_or_default(),
            "date_sort": date_sort,
            "date_display": row.date_display.clone().unwrap_or_default(),
            "flags": {
                "seen": flags.seen,
                "answered": flags.answered,
                "forwarded": flags.forwarded,
                "flagged": flags.flagged,
            },
            "has_attachments": row.has_attachments,
            "is_invite": row.is_invite,
            "selector": Selector::for_message(account, row).to_string(),
        })
    }

    /// A listing built from [`WireRow`] and the `date_sort` column is the
    /// listing the `json!` literal and a fresh `resolve_date` parse built, to
    /// the byte, over the dates that could tell them apart: offsets that cross
    /// midnight in UTC, the epoch itself (which stamps as the column's "no
    /// date" `0`), a pre-epoch date, an unparsable and an empty header, and a
    /// far-future year; plus absent and present Cc/Reply-To/Bcc, every flag,
    /// an empty subject and a `Message-ID` the selector has to percent-encode.
    #[test]
    fn a_wire_row_is_the_json_literal_it_replaced() {
        use crate::ingest::{ingest_message, IngestInput};
        use crate::parse::FetchedEmail;
        use crate::types::MessageFlags;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.sqlite3");
        let store = Store::open(&path).expect("store");
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let dates = [
            "Mon, 01 Jan 2024 09:00:00 +0000",
            "Tue, 02 Jan 2024 01:30:00 +0530",
            "Tue, 02 Jan 2024 22:15:07 -0800",
            "Thu, 01 Jan 1970 00:00:00 +0000",
            "Wed, 31 Dec 1969 23:00:00 +0000",
            "not a date at all",
            "",
            "Fri, 31 Dec 2100 23:59:59 +1400",
            "2 Jan 2024 08:00:00 GMT",
            "Sat, 31 Dec 2016 23:59:60 +0000",
            "Sat, 31 Dec 2016 23:59:60 +0100",
        ];
        for (index, date) in dates.iter().enumerate() {
            let odd = index % 2 == 1;
            let email = FetchedEmail {
                from: if index == 6 {
                    String::new()
                } else {
                    format!("Sender {index} <s{index}@example.com>")
                },
                to: "me@example.com".into(),
                cc: odd.then(|| "cc@example.com".to_string()),
                reply_to: (index % 3 == 0).then(|| "reply@example.com".to_string()),
                bcc: (index == 4).then(|| "hidden@example.com".to_string()),
                subject: if index == 5 {
                    String::new()
                } else {
                    format!("subject {index}")
                },
                date: (*date).into(),
                body_text: format!("body {index}"),
                html_body: None,
                has_attachments: index == 2,
                server_has_attachments: None,
                message_id: Some(format!("<odd {index}/%?#@example.com>")),
                attachments: Vec::new(),
                flags: MessageFlags {
                    seen: odd,
                    answered: index % 3 == 1,
                    forwarded: index % 4 == 2,
                    flagged: index == 7,
                },
                calendar_ics: None,
                event: None,
            };
            let input = IngestInput {
                account: "alpha",
                mailbox: "inbox",
                uid: index as i64 + 1,
                email: &email,
                raw: None,
            };
            ingest_message(&store, &blobs, &input).expect("ingests");
        }

        for limit in [None, Some(4), Some(0)] {
            let rows = read::list_mailbox(&store, "alpha", "inbox").expect("rows");
            let shown: Vec<Value> = rows
                .iter()
                .take(limit.unwrap_or(usize::MAX))
                .map(|row| legacy_row("alpha", row))
                .collect();
            let legacy = json!({
                "account": "alpha",
                "mailbox": "inbox",
                "total": rows.len(),
                "messages": shown,
            });
            let built = ListRead {
                name: "alpha".into(),
                mailbox: "inbox".into(),
                limit,
                path: path.clone(),
                notes: dir.path().join(crate::daemon::notes::NOTES_FILE),
            }
            .run()
            .expect("lists");
            assert_eq!(
                serde_json::to_string(&built).unwrap(),
                serde_json::to_string(&legacy).unwrap(),
                "limit {limit:?}"
            );
            // `to_json`, which search answers through, is the same row too.
            for row in &rows {
                assert_eq!(
                    serde_json::to_string(&to_json("alpha", row, &Twins::default(), None)).unwrap(),
                    serde_json::to_string(&legacy_row("alpha", row)).unwrap()
                );
            }
        }
    }

    /// A stored row with every optional header set or not by `index`, and a
    /// subject that needs escaping, so the encoder meets the shapes a real
    /// listing carries.
    fn sample_row(index: i64) -> MessageRow {
        MessageRow {
            id: 1000 + index,
            mailbox: "inbox".to_string(),
            uid: index + 1,
            message_id: format!("<row {index}/%?#@example.com>"),
            from: (index % 5 != 0).then(|| format!("Sender {index} <s{index}@example.com>")),
            to: Some("me@example.com".to_string()),
            cc: (index % 2 == 1).then(|| "cc@example.com".to_string()),
            reply_to: (index % 3 == 0).then(|| "reply@example.com".to_string()),
            bcc: None,
            subject: Some(format!("Bericht \"{index}\" \u{fc}ber Antr\u{e4}ge\n")),
            date_display: Some("Thu, 2 Jul 2026 13:57:30 +0200".to_string()),
            flags: Some(if index % 2 == 0 { "\\Seen" } else { "" }.to_string()),
            has_attachments: index % 4 == 0,
            body_blob: None,
            thread_id: None,
            is_invite: index % 7 == 0,
        }
    }

    /// `frame::encode` of one `message.rows` notification built as a `Value`,
    /// with the keys inserted in sorted order so the comparison holds whether
    /// or not `serde_json` keeps insertion order.
    fn value_frame(offset: usize, operation_id: &str, rows: &[MessageRow]) -> Vec<u8> {
        let rows: Vec<Value> = rows
            .iter()
            .map(|row| {
                serde_json::to_value(WireRow::new(
                    "alpha",
                    row,
                    wire_date_sort(row, Some(0)),
                    &Twins::default(),
                    None,
                ))
                .expect("a row serialises")
            })
            .collect();
        mp_protocol::frame::encode(&json!({
            "jsonrpc": "2.0",
            "method": "message.rows",
            "params": {"offset": offset, "operation_id": operation_id, "rows": rows},
        }))
        .expect("a notification encodes")
    }

    /// Every hand-built chunk frame is `frame::encode` of the same notification
    /// as a `Value`, byte for byte, and the chunks are contiguous: the first
    /// starts at 0, each next one where the last ended, and together they carry
    /// every row once, in order.
    #[test]
    fn a_chunk_frame_is_frame_encode_of_the_same_notification() {
        let rows: Vec<MessageRow> = (0..40).map(sample_row).collect();
        let id = "8f2c41d6b0e94a7fa3c5d81e6b0947fc";
        // About three rows a chunk, so the stream has many chunks and a short
        // last one.
        let mut chunks = ChunkEncoder::new(
            mp_protocol::METHOD_MESSAGE_ROWS,
            id,
            1000,
            MAX_RESPONSE_BYTES,
        );
        let mut frames = Vec::new();
        for row in &rows {
            chunks
                .push(&WireRow::new(
                    "alpha",
                    row,
                    wire_date_sort(row, Some(0)),
                    &Twins::default(),
                    None,
                ))
                .expect("a small row fits");
            while let Some(frame) = chunks.next_frame() {
                frames.push(frame);
            }
        }
        chunks.finish();
        while let Some(frame) = chunks.next_frame() {
            frames.push(frame);
        }
        assert!(
            frames.len() > 5,
            "the budget splits the rows: {}",
            frames.len()
        );

        let mut offset = 0;
        for frame in &frames {
            let decoded: Value = serde_json::from_slice(frame).expect("a frame is JSON");
            assert_eq!(decoded["params"]["offset"], json!(offset));
            let count = decoded["params"]["rows"].as_array().expect("rows").len();
            assert!(count > 0, "no chunk is empty");
            assert_eq!(
                frame,
                &value_frame(offset, id, &rows[offset..offset + count]),
                "the chunk at offset {offset} is frame::encode's bytes"
            );
            assert_eq!(frame.iter().filter(|b| **b == b'\n').count(), 1);
            offset += count;
        }
        assert_eq!(offset, rows.len(), "the chunks carry every row once");

        let mut empty = ChunkEncoder::new(
            mp_protocol::METHOD_MESSAGE_ROWS,
            id,
            1000,
            MAX_RESPONSE_BYTES,
        );
        empty.finish();
        assert_eq!(empty.next_frame(), None, "zero rows stream no chunk");
    }

    /// A chunk closes once its rows reach the budget, so no frame is larger
    /// than the budget plus one row plus the envelope; a row that would push a
    /// chunk over the cap opens the next chunk instead; and a row whose frame
    /// is over the cap even alone is `TooLarge` with the cap and the size.
    #[test]
    fn no_chunk_frame_passes_the_cap_and_an_oversized_row_is_refused() {
        let rows: Vec<MessageRow> = (0..20).map(sample_row).collect();
        let encoded: Vec<Vec<u8>> = rows
            .iter()
            .map(|row| {
                serde_json::to_vec(&WireRow::new(
                    "alpha",
                    row,
                    wire_date_sort(row, Some(0)),
                    &Twins::default(),
                    None,
                ))
                .expect("encodes")
            })
            .collect();
        let largest = encoded.iter().map(Vec::len).max().expect("rows");
        let envelope = value_frame(0, "op", &[]).len();

        // A budget far above the cap: only the cap closes a chunk.
        let cap = envelope + 3 * largest;
        let mut chunks =
            ChunkEncoder::new(mp_protocol::METHOD_MESSAGE_ROWS, "op", usize::MAX / 2, cap);
        let mut offset = 0;
        for row in &rows {
            chunks
                .push(&WireRow::new(
                    "alpha",
                    row,
                    wire_date_sort(row, Some(0)),
                    &Twins::default(),
                    None,
                ))
                .expect("every row fits alone");
        }
        chunks.finish();
        while let Some(frame) = chunks.next_frame() {
            assert!(frame.len() <= cap, "{} > {cap}", frame.len());
            let decoded: Value = serde_json::from_slice(&frame).expect("JSON");
            assert_eq!(decoded["params"]["offset"], json!(offset));
            offset += decoded["params"]["rows"].as_array().expect("rows").len();
        }
        assert_eq!(offset, rows.len());

        // A budget of one byte: every row is its own chunk.
        let mut chunks = ChunkEncoder::new(
            mp_protocol::METHOD_MESSAGE_ROWS,
            "op",
            1,
            MAX_RESPONSE_BYTES,
        );
        for row in &rows {
            chunks
                .push(&WireRow::new(
                    "alpha",
                    row,
                    wire_date_sort(row, Some(0)),
                    &Twins::default(),
                    None,
                ))
                .expect("fits");
        }
        let mut frames = 0;
        while let Some(frame) = chunks.next_frame() {
            assert!(frame.len() <= envelope + largest + 2);
            frames += 1;
        }
        assert_eq!(frames, rows.len());

        // A cap below one row's frame.
        let mut chunks = ChunkEncoder::new(
            mp_protocol::METHOD_MESSAGE_ROWS,
            "op",
            ROWS_CHUNK_BYTES,
            envelope + 10,
        );
        let refused = chunks
            .push(&WireRow::new(
                "alpha",
                &rows[0],
                wire_date_sort(&rows[0], Some(0)),
                &Twins::default(),
                None,
            ))
            .expect_err("the row does not fit in any frame");
        let ChunkError::TooLarge { limit, seen } = refused else {
            panic!("not a TooLarge: {refused:?}");
        };
        assert_eq!(limit, envelope + 10);
        assert_eq!(seen, value_frame(0, "op", &rows[..1]).len());
        assert_eq!(
            chunks.next_frame(),
            None,
            "nothing of the failed row goes out"
        );

        let error = ChunkError::TooLarge { limit, seen }.into_domain("alpha", "inbox", 0);
        assert_eq!(
            error.code(),
            i64::from(mp_protocol::ErrorCode::FrameTooLarge.code())
        );
        assert_eq!(error.data(), Some(json!({"limit": limit, "seen": seen})));
    }

    /// The method is a client-scoped operation, and a chunk's budget is 1 MiB.
    #[test]
    fn the_stream_is_a_client_scoped_operation_with_a_one_mib_budget() {
        assert_eq!(ROWS_CHUNK_BYTES, 1 << 20);
        assert_eq!(
            MESSAGE_STREAM_METHOD_SPECS[0].cancel_scope,
            super::super::super::dispatch::CancelScope::ClientScoped
        );
        assert_eq!(MESSAGE_STREAM_METHOD_SPECS[0].kind, MethodKind::Operation);
        let conversations = MESSAGE_CONVERSATION_METHOD_SPECS[0];
        assert_eq!(
            conversations.name,
            mp_protocol::listing::METHOD_MESSAGE_LIST_CONVERSATIONS
        );
        assert_eq!(
            conversations.cancel_scope,
            super::super::super::dispatch::CancelScope::ClientScoped
        );
        assert_eq!(conversations.kind, MethodKind::Operation);
    }

    /// A folded conversation over a [`sample_row`], the newest member in
    /// another mailbox, so `latest` and the row's dates differ.
    fn sample_conversation(index: i64) -> read::Conversation {
        let latest = sample_row(index);
        read::Conversation {
            thread_id: latest.message_id.clone(),
            message_ids: vec![latest.message_id.clone()],
            member_ids: vec![latest.id, latest.id - 1],
            latest: (latest, Some(1_782_993_450 + index)),
            date_sort: Some(1_783_000_000 + index),
            date_display: Some(format!("Fri, 3 Jul 2026 0{}:00:00 +0200", index % 10)),
            count: 2 + index as usize % 3,
            unread: index as usize % 2,
            participants: vec![format!("P {index} <p{index}@example.com>")],
            mailboxes: vec!["inbox".to_string(), "sent".to_string()],
            has_attachments: index % 3 == 0,
            flagged: index % 4 == 0,
            has_draft: index % 5 == 0,
        }
    }

    /// A `message.conversations` frame the encoder builds by hand is
    /// `frame::encode` of the same notification as a `Value`, byte for byte,
    /// starts with the conversation prefix, and decodes into the typed
    /// [`mp_protocol::listing::ConversationRow`] whose `latest` is the flat
    /// row of the same message (#0142).
    #[test]
    fn a_conversation_chunk_frame_is_frame_encode_of_the_same_notification() {
        use mp_protocol::listing::{ConversationRowsChunk, MessageListRow};

        let conversations: Vec<read::Conversation> = (0..30).map(sample_conversation).collect();
        let rows = StreamRows::Conversations(conversations.clone(), Twins::default());
        assert_eq!(rows.method(), mp_protocol::METHOD_MESSAGE_CONVERSATIONS);
        let id = "3b7e90c2d14f4a8e9f6c0a5d2e8b1c47";
        let mut chunks = ChunkEncoder::new(rows.method(), id, 2000, MAX_RESPONSE_BYTES);
        let mut frames = Vec::new();
        for index in 0..rows.len() {
            rows.push("alpha", index, &mut chunks, &NoteMarks::default())
                .expect("a small row fits");
        }
        chunks.finish();
        while let Some(frame) = chunks.next_frame() {
            frames.push(frame);
        }
        assert!(frames.len() > 3, "the budget splits the rows");

        let mut offset = 0;
        for frame in &frames {
            let line = std::str::from_utf8(frame).expect("UTF-8").trim_end();
            let chunk = ConversationRowsChunk::from_frame_line(line).expect("the typed fast path");
            assert_eq!(chunk.offset as usize, offset);
            let count = chunk.rows.len();
            let values: Vec<Value> = conversations[offset..offset + count]
                .iter()
                .map(|c| {
                    serde_json::to_value(WireConversation::new(
                        "alpha",
                        c,
                        &Twins::default(),
                        &NoteMarks::default(),
                    ))
                    .expect("a value")
                })
                .collect();
            let expected = mp_protocol::frame::encode(&json!({
                "jsonrpc": "2.0",
                "method": "message.conversations",
                "params": {"offset": offset, "operation_id": id, "rows": values},
            }))
            .expect("encodes");
            assert_eq!(
                frame, &expected,
                "the chunk at {offset} is frame::encode's bytes"
            );
            for (row, conversation) in chunk.rows.iter().zip(&conversations[offset..]) {
                let (latest, stamped) = &conversation.latest;
                let flat: MessageListRow = serde_json::from_value(
                    serde_json::to_value(WireRow::new(
                        "alpha",
                        latest,
                        wire_date_sort(latest, *stamped),
                        &Twins::default(),
                        None,
                    ))
                    .expect("a value"),
                )
                .expect("a row");
                assert_eq!(row.latest, flat, "latest is the flat row byte for byte");
                assert_eq!(row.member_ids, conversation.member_ids);
                assert_eq!(
                    row.date_display,
                    conversation.date_display.clone().unwrap_or_default()
                );
                assert_eq!(row.has_draft, conversation.has_draft);
            }
            offset += count;
        }
        assert_eq!(offset, conversations.len());
    }

    /// `message.list` with `limit: null` over a large mailbox, timed in process:
    /// the store read alone, the whole method, and the frame the server would
    /// encode from its answer (`docs/baselines/message-list-unbounded.md`).
    /// Then `message.list_stream` (#0138): the read plus every chunk encoded
    /// to bytes, and the client's decode of those chunks into rows.
    ///
    /// Points at a fixture `examples/mkfixture.rs` built, named by
    /// `MP_BENCH_FIXTURE`, and prints nothing but a skip line without one:
    ///
    /// ```sh
    /// target/release/examples/mkfixture --out /var/tmp/mp-bench-50k --rows 50000
    /// MP_BENCH_FIXTURE=/var/tmp/mp-bench-50k cargo test --release --lib \
    ///   message_list_unbounded_bench -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "a benchmark over a generated fixture; see the doc comment"]
    fn message_list_unbounded_bench() {
        use std::time::Instant;

        let Some(root) = std::env::var_os("MP_BENCH_FIXTURE").map(std::path::PathBuf::from) else {
            eprintln!("MP_BENCH_FIXTURE is unset; nothing to measure");
            return;
        };
        let mailbox = std::env::var("MP_BENCH_MAILBOX").unwrap_or_else(|_| "Bulk".to_string());
        let _data = crate::config::test_env::DataDirOverride::set(root.join("data"));
        let toml = fs::read_to_string(root.join("config/config.toml")).expect("fixture config");
        let config: crate::config::GlobalConfig = toml::from_str(&toml).expect("parses");
        let accounts = config.accounts;
        let params = json!({"account": "alpha", "mailbox": mailbox, "limit": null});

        // Median of eleven after one discarded warm-up, min and max beside it:
        // the protocol of `docs/baselines/pre-daemon/workloads.md`.
        fn sample(mut run: impl FnMut()) -> (f64, f64, f64) {
            run();
            let mut ms: Vec<f64> = (0..11)
                .map(|_| {
                    let started = Instant::now();
                    run();
                    started.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            (ms[5], ms[0], ms[10])
        }

        let path = crate::config::store_path("alpha");
        let resolved = resolve_mailbox(
            accounts.iter().find(|a| a.name == "alpha").expect("alpha"),
            &mailbox,
        )
        .expect("mailbox");
        let read_only = sample(|| {
            let store = Store::open(&path).expect("store");
            let rows = read::list_mailbox(&store, "alpha", &resolved).expect("rows");
            std::hint::black_box(rows);
        });
        // The pre-(perf) answer, rebuilt from the oracle in the same run, so a
        // before/after pair is taken under the same host load.
        let legacy = sample(|| {
            let store = Store::open(&path).expect("store");
            let rows = read::list_mailbox(&store, "alpha", &resolved).expect("rows");
            let messages: Vec<Value> = rows.iter().map(|row| legacy_row("alpha", row)).collect();
            std::hint::black_box(json!({
                "account": "alpha",
                "mailbox": resolved,
                "total": rows.len(),
                "messages": messages,
            }));
        });
        let method = sample(|| {
            std::hint::black_box(list(&params, &accounts).expect("lists"));
        });
        // Two references for what the remaining time is: the rows alone with
        // no JSON at all, and the rows serialised straight to bytes, which is
        // the floor an answer that skipped the `Value` tree would reach.
        let store = Store::open(&path).expect("store");
        let (dated, _) = read::list_mailbox_dated(&store, "alpha", &resolved, None).expect("rows");
        let wire_only = sample(|| {
            for (row, stamped) in &dated {
                std::hint::black_box(WireRow::new(
                    "alpha",
                    row,
                    wire_date_sort(row, *stamped),
                    &Twins::default(),
                    None,
                ));
            }
        });
        let to_bytes = sample(|| {
            let rows: Vec<WireRow<'_>> = dated
                .iter()
                .map(|(row, stamped)| {
                    WireRow::new(
                        "alpha",
                        row,
                        wire_date_sort(row, *stamped),
                        &Twins::default(),
                        None,
                    )
                })
                .collect();
            std::hint::black_box(serde_json::to_vec(&rows).expect("encodes"));
        });
        let answer = list(&params, &accounts).expect("lists");
        let rows = answer["messages"].as_array().map_or(0, Vec::len);
        let reply = json!({"jsonrpc": "2.0", "id": 1, "result": answer});
        let encode = sample(|| {
            std::hint::black_box(mp_protocol::frame::encode(&reply).expect("encodes"));
        });
        let bytes = mp_protocol::frame::encode(&reply).expect("encodes").len();
        let decode = sample(|| {
            let bytes = mp_protocol::frame::encode(&reply).expect("encodes");
            let value: Value = serde_json::from_slice(&bytes).expect("decodes");
            std::hint::black_box(value);
        });
        // `message.list_stream` (#0138), the daemon's side: the store read the
        // handler makes before it answers, then every row encoded into
        // `message.rows` frames as bytes, the producer's work minus the writes.
        let encode_chunks = |dated: &[read::DatedRow]| -> Vec<Vec<u8>> {
            let mut chunks = ChunkEncoder::new(
                mp_protocol::METHOD_MESSAGE_ROWS,
                "op-bench",
                ROWS_CHUNK_BYTES,
                MAX_RESPONSE_BYTES,
            );
            let mut frames = Vec::new();
            for (row, stamped) in dated {
                chunks
                    .push(&WireRow::new(
                        "alpha",
                        row,
                        wire_date_sort(row, *stamped),
                        &Twins::default(),
                        None,
                    ))
                    .expect("a row fits");
                while let Some(frame) = chunks.next_frame() {
                    frames.push(frame);
                }
            }
            chunks.finish();
            while let Some(frame) = chunks.next_frame() {
                frames.push(frame);
            }
            frames
        };
        let stream_daemon = sample(|| {
            let dated = read_dated("alpha", &resolved, &path).expect("rows");
            std::hint::black_box(encode_chunks(&dated));
        });
        // `message.list_conversations` (#0142), the daemon's side on the same
        // terms: the two-statement read, the fold and the drafts join, then
        // every conversation encoded into `message.conversations` frames. The
        // read moves into the rows as the handler moves it, with no copy.
        let encode_conversations = |rows: StreamRows| -> Vec<Vec<u8>> {
            let mut chunks = ChunkEncoder::new(
                rows.method(),
                "op-bench",
                ROWS_CHUNK_BYTES,
                MAX_RESPONSE_BYTES,
            );
            let mut frames = Vec::new();
            for index in 0..rows.len() {
                rows.push("alpha", index, &mut chunks, &NoteMarks::default())
                    .expect("a row fits");
                while let Some(frame) = chunks.next_frame() {
                    frames.push(frame);
                }
            }
            chunks.finish();
            while let Some(frame) = chunks.next_frame() {
                frames.push(frame);
            }
            frames
        };
        let conversations_read = sample(|| {
            std::hint::black_box(read_conversations("alpha", &resolved, &path).expect("rows"));
        });
        let conversations_daemon = sample(|| {
            let conversations = read_conversations("alpha", &resolved, &path).expect("rows");
            std::hint::black_box(encode_conversations(conversations));
        });
        let conversations = read_conversations("alpha", &resolved, &path).expect("rows");
        let StreamRows::Conversations(listed, twins) = &conversations else {
            unreachable!("read_conversations reads conversations")
        };
        let largest_conversation = listed
            .iter()
            .map(|c| {
                serde_json::to_vec(&WireConversation::new(
                    "alpha",
                    c,
                    twins,
                    &NoteMarks::default(),
                ))
                .expect("encodes")
                .len()
            })
            .max()
            .unwrap_or(0);
        let conversation_count = conversations.len();
        let conversation_frames = encode_conversations(conversations);
        let largest_conversation_frame =
            conversation_frames.iter().map(Vec::len).max().unwrap_or(0);
        assert!(
            largest_conversation_frame <= ROWS_CHUNK_BYTES + largest_conversation + 256,
            "a {largest_conversation_frame}-byte frame is over the budget plus one row plus the envelope"
        );

        let frames = encode_chunks(&dated);
        let stream_bytes: usize = frames.iter().map(Vec::len).sum();
        let largest_frame = frames.iter().map(Vec::len).max().unwrap_or(0);
        // The client's side, as `mp-client`'s connection and collector do it
        // since PERSO-106: each frame line decoded straight into its typed
        // chunk, no `Value` on the way, and the chunks' rows moved into one
        // `Vec`.
        let stream_client = sample(|| {
            let mut decoder = mp_protocol::frame::Decoder::new(MAX_RESPONSE_BYTES);
            let mut rows: Vec<mp_protocol::listing::MessageListRow> =
                Vec::with_capacity(dated.len());
            for frame in &frames {
                let chunks = decoder
                    .push_with(frame, |line| {
                        Ok(
                            mp_protocol::listing::MessageRowsChunk::from_frame_line(line)
                                .expect("a chunk in the daemon's spelling"),
                        )
                    })
                    .expect("a frame decodes");
                for chunk in chunks {
                    rows.extend(chunk.rows);
                }
            }
            assert_eq!(rows.len(), dated.len());
            std::hint::black_box(rows);
        });
        // The same before PERSO-106, for reference: each frame through the
        // line decoder into a `Value`, the notification out of it, and every
        // row through `row_from_wire` into one `Vec`.
        let stream_client_value = sample(|| {
            let mut decoder = mp_protocol::frame::Decoder::new(MAX_RESPONSE_BYTES);
            let mut rows: Vec<mp_protocol::listing::MessageListRow> =
                Vec::with_capacity(dated.len());
            for frame in &frames {
                for value in decoder.push(frame).expect("a frame decodes") {
                    let notification: mp_protocol::Notification =
                        serde_json::from_value(value).expect("a notification");
                    let chunk = notification.params["rows"].as_array().expect("rows");
                    rows.extend(chunk.iter().map(mp_client::queries::row_from_wire));
                }
            }
            assert_eq!(rows.len(), dated.len());
            std::hint::black_box(rows);
        });

        let show = |(median, min, max): (f64, f64, f64)| format!("{median:.1} {min:.1} {max:.1}");
        eprintln!(
            "rows {rows}, frame {bytes} bytes, cap {}",
            mp_protocol::MAX_RESPONSE_BYTES
        );
        eprintln!(
            "store read (list_mailbox)   ms median min max: {}",
            show(read_only)
        );
        eprintln!(
            "legacy json! rows (before)  ms median min max: {}",
            show(legacy)
        );
        eprintln!(
            "message.list (read + rows)  ms median min max: {}",
            show(method)
        );
        eprintln!(
            "  WireRow::new only (ref)    ms median min max: {}",
            show(wire_only)
        );
        eprintln!(
            "  rows straight to bytes(ref) ms median min max: {}",
            show(to_bytes)
        );
        eprintln!(
            "frame::encode of the reply  ms median min max: {}",
            show(encode)
        );
        eprintln!(
            "encode + client-side parse  ms median min max: {}",
            show(decode)
        );
        eprintln!(
            "stream: {} frames, {stream_bytes} bytes, the largest {largest_frame}",
            frames.len()
        );
        eprintln!(
            "list_stream read + chunks   ms median min max: {}",
            show(stream_daemon)
        );
        eprintln!(
            "  client decode of chunks    ms median min max: {}",
            show(stream_client)
        );
        eprintln!(
            "  same through a Value (ref) ms median min max: {}",
            show(stream_client_value)
        );
        eprintln!(
            "conversations: {} rows, {} frames, {} bytes, the largest {largest_conversation_frame}",
            conversation_count,
            conversation_frames.len(),
            conversation_frames.iter().map(Vec::len).sum::<usize>()
        );
        eprintln!(
            "  list_conversations read    ms median min max: {}",
            show(conversations_read)
        );
        eprintln!(
            "list_conversations + chunks ms median min max: {} ({:.2}x the stream)",
            show(conversations_daemon),
            conversations_daemon.0 / stream_daemon.0
        );
    }

    /// The `settle: true` path of the mutations, which only a server call
    /// reaches, driven without one (PERSO-242): `alice`'s store under a
    /// tempdir data directory, a ready runtime for her in the table so a drain
    /// request is observable, and an executor standing in for the server
    /// through [`mutate_with`]'s seam.
    mod settle {
        use super::*;
        use std::sync::Mutex;
        use std::time::Duration;

        use futures::FutureExt as _;

        use crate::config::test_env::TestDataDir;
        use crate::daemon::config::{ConfigState, Snapshot};
        use crate::daemon::runtime::account::{AccountRuntime, TickHooks};
        use crate::daemon::server::RuntimeTable;
        use crate::ops::ServerOp;
        use crate::reconcile::tests::{fixture_in, Fixture};

        /// One seeded daemon: fields drop in order, the data directory last.
        struct Seeded {
            fx: Fixture,
            /// The message every test mutates, `inbox/1`.
            id: i64,
            snapshot: Snapshot,
            runtime: Arc<AccountRuntime>,
            runtimes: RuntimeTable,
            /// Where a settle announces what it rolled back.
            canonical: Arc<crate::daemon::state::CanonicalState>,
            _data: TestDataDir,
        }

        fn seeded() -> Seeded {
            // Hooks that do nothing: no test here runs a tick, and the drain a
            // request asks for is run by hand, so its order is observable.
            let idle = || -> crate::daemon::runtime::account::DrainHook {
                Arc::new(|_ctx| async { String::new() }.boxed())
            };
            seeded_with(TickHooks {
                outbox: idle(),
                mutations: idle(),
                body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
            })
        }

        /// [`seeded`], with a runtime whose ticks run `hooks`.
        fn seeded_with(hooks: TickHooks) -> Seeded {
            seeded_as(
                AccountConfig {
                    name: "alice".to_string(),
                    ..Default::default()
                },
                hooks,
            )
        }

        /// [`seeded`], for `alice` configured as `account`.
        fn seeded_as(account: AccountConfig, hooks: TickHooks) -> Seeded {
            let data = TestDataDir::new();
            let dir = crate::config::account_dir("alice");
            let fx = fixture_in(&dir);
            let id = fx.ingest_plain("inbox", 1, "Receipt");
            let snapshot = Snapshot {
                revision: 0,
                state: ConfigState::Ok,
                config: Arc::new(crate::config::GlobalConfig::default()),
                accounts: Arc::new(vec![account.clone()]),
            };
            let runtime =
                Arc::new(AccountRuntime::start_at_with_hooks(&dir, account, 1, hooks).unwrap());
            let runtimes = RuntimeTable::default();
            runtimes.insert(Arc::clone(&runtime));
            let canonical = Arc::new(crate::daemon::state::CanonicalState::new(
                crate::daemon::state::InstanceId::new("test"),
                vec![crate::daemon::state::AccountSeed {
                    name: "alice".to_string(),
                    mailboxes: Vec::new(),
                }],
            ));
            Seeded {
                fx,
                id,
                snapshot,
                runtime,
                runtimes,
                canonical,
                _data: data,
            }
        }

        impl Seeded {
            async fn call<E: OpExecutor>(
                &self,
                kind: Kind,
                params: Value,
                server: impl FnOnce(&AccountConfig) -> Result<E, RpcError>,
            ) -> Result<(Value, String), RpcError> {
                self.call_within(pending_ops::SETTLE_PATIENCE, kind, params, server)
                    .await
            }

            /// [`Seeded::call`], whose settle spends `patience` at most on
            /// the older ops of its message while the turn is free.
            async fn call_within<E: OpExecutor>(
                &self,
                patience: Duration,
                kind: Kind,
                params: Value,
                server: impl FnOnce(&AccountConfig) -> Result<E, RpcError>,
            ) -> Result<(Value, String), RpcError> {
                mutate_with(
                    &params,
                    &self.snapshot,
                    kind,
                    &self.runtimes,
                    &self.canonical,
                    patience,
                    server,
                )
                .await
            }

            /// Every pending op of `alice`, oldest first.
            fn ops(&self) -> Queue {
                ops_in(&self.fx.store)
            }
        }

        /// The pending ops of a store as `(kind, state)`, oldest first.
        type Queue = Vec<(String, String)>;

        /// What another client does while an op is on the server.
        type Meanwhile = Box<dyn FnOnce(&Store) + Send>;

        fn ops_in(store: &Store) -> Queue {
            let mut stmt = store
                .conn()
                .prepare("SELECT kind, state FROM pending_ops ORDER BY id")
                .unwrap();
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }

        /// The server, as far as a mutation can tell: it logs each op it is
        /// handed and the queue as it stood at that moment, and runs what
        /// another client did meanwhile once, while the first op is on it.
        struct FakeServer {
            name: &'static str,
            log: Arc<Mutex<Vec<String>>>,
            store: std::path::PathBuf,
            queue: Arc<Mutex<Vec<Queue>>>,
            meanwhile: Option<Meanwhile>,
            /// What the server answers every op with, `None` to take it.
            refusal: Option<&'static str>,
        }

        impl FakeServer {
            fn new(name: &'static str, log: &Arc<Mutex<Vec<String>>>, store: &Store) -> Self {
                FakeServer {
                    name,
                    log: Arc::clone(log),
                    store: store.path().to_path_buf(),
                    queue: Arc::default(),
                    meanwhile: None,
                    refusal: None,
                }
            }
        }

        impl OpExecutor for FakeServer {
            async fn execute(&mut self, op: &ServerOp) -> anyhow::Result<()> {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", self.name, op.kind()));
                let store = Store::open(&self.store)?;
                self.queue.lock().unwrap().push(ops_in(&store));
                if let Some(meanwhile) = self.meanwhile.take() {
                    meanwhile(&store);
                }
                match self.refusal {
                    Some(refusal) => Err(anyhow::anyhow!(refusal)),
                    None => Ok(()),
                }
            }
        }

        fn by_row(id: i64) -> Value {
            json!({"account": "alice", "row_id": id})
        }

        /// A refused resolution, for a call that must not resolve a server.
        fn no_server(_: &AccountConfig) -> Result<FakeServer, RpcError> {
            panic!("settle: false resolved a server")
        }

        /// `mp mail archive`: the op is committed `settling`, run by the caller
        /// once, and retired, and the row lands in the archive. Committed
        /// for the drain instead, the settle would refuse it as the drain's
        /// and every `mp mail move`, `mp mail archive` and `mp mail delete` would fail
        /// with the op left queued (PERSO-242).
        #[tokio::test]
        async fn a_settled_mutation_runs_its_op_as_the_caller_and_lands() {
            let daemon = seeded();
            let log = Arc::default();
            let server = FakeServer::new("caller", &log, &daemon.fx.store);
            let queue = Arc::clone(&server.queue);

            let (result, _) = daemon
                .call(Kind::Archive, by_row(daemon.id), |_| Ok(server))
                .await
                .unwrap();

            assert_eq!(result["moved_to"]["mailbox"], "archive");
            assert_eq!(*log.lock().unwrap(), ["caller move"]);
            assert_eq!(
                *queue.lock().unwrap(),
                [[("move".to_string(), "settling".to_string())]],
                "on the server, the op was the caller's"
            );
            assert!(daemon.ops().is_empty(), "retired: {:?}", daemon.ops());
            let row = read::find_by_id(&daemon.fx.store, daemon.id)
                .unwrap()
                .unwrap();
            assert_eq!(row.mailbox, "archive");
        }

        /// `settle: false`, the TUI's call: the op is committed `queued` for
        /// the drain and no server is resolved.
        #[tokio::test]
        async fn a_queued_mutation_commits_its_op_for_the_drain() {
            let daemon = seeded();
            let mut params = by_row(daemon.id);
            params["settle"] = json!(false);

            daemon.call(Kind::Archive, params, no_server).await.unwrap();

            assert_eq!(daemon.ops(), [("move".to_string(), "queued".to_string())]);
        }

        /// A star the TUI queues while `mp mail archive` is on the server is held
        /// back behind the archive (PERSO-236). The settle asks for the drain
        /// once the archive is done, so the star runs after the debounce and
        /// not at the next periodic tick (PERSO-242).
        #[tokio::test]
        async fn a_settled_mutation_asks_for_the_drain_an_op_held_behind_it_waits_for() {
            let daemon = seeded();
            let mut requests = daemon.runtime.drain_requests();
            let asked_before = *requests.borrow_and_update();
            let log = Arc::default();
            let id = daemon.id;
            let server = FakeServer {
                meanwhile: Some(Box::new(move |store: &Store| {
                    let star = ServerOp::SetFlagged {
                        message_id: "<inbox-1@example.com>".to_string(),
                        mailbox: "Archive".to_string(),
                        flagged: true,
                        copy: None,
                    };
                    pending_ops::apply_set_flagged(
                        store,
                        "alice",
                        id,
                        true,
                        star,
                        pending_ops::Runner::Drain,
                    )
                    .unwrap()
                    .unwrap();
                })),
                ..FakeServer::new("caller", &log, &daemon.fx.store)
            };

            daemon
                .call(Kind::Archive, by_row(daemon.id), |_| Ok(server))
                .await
                .unwrap();

            assert_eq!(
                *requests.borrow_and_update(),
                asked_before + 1,
                "the settle asked for one drain"
            );
            assert_eq!(
                daemon.ops(),
                [("set_flagged".to_string(), "queued".to_string())]
            );
            let mut drainer = FakeServer::new("drain", &log, &daemon.fx.store);
            let drained = pending_ops::drain(
                &daemon.fx.store,
                &daemon.fx.blobs,
                "alice",
                &mut drainer,
                crate::outbox::unix_now(),
            )
            .await
            .unwrap();
            assert_eq!(drained.completed, 1);
            assert_eq!(*log.lock().unwrap(), ["caller move", "drain set_flagged"]);
        }

        /// The same star, with the archive refused: the star is rolled back
        /// and parked with it unrun, and the TUI that queued it is told, as
        /// the drain tells it of the ops it parks. The settle used to drop
        /// it, so it reached no `mutations.rolled_back` and no error, and the
        /// drain skips a parked row (PERSO-243).
        #[tokio::test]
        async fn a_refused_settled_move_reports_the_later_op_it_rolled_back() {
            use crate::daemon::state::{Change, ConnectionId};
            let daemon = seeded();
            let conn = ConnectionId(1);
            let mut events = daemon.canonical.subscribe(conn);
            daemon.canonical.bootstrap(conn);
            let log = Arc::default();
            let id = daemon.id;
            let star = Arc::new(Mutex::new(0));
            let starred = Arc::clone(&star);
            let server = FakeServer {
                meanwhile: Some(Box::new(move |store: &Store| {
                    let op = ServerOp::SetFlagged {
                        message_id: "<inbox-1@example.com>".to_string(),
                        mailbox: "Archive".to_string(),
                        flagged: true,
                        copy: None,
                    };
                    *starred.lock().unwrap() = pending_ops::apply_set_flagged(
                        store,
                        "alice",
                        id,
                        true,
                        op,
                        pending_ops::Runner::Drain,
                    )
                    .unwrap()
                    .unwrap();
                })),
                refusal: Some("NO refused"),
                ..FakeServer::new("caller", &log, &daemon.fx.store)
            };

            let err = daemon
                .call(Kind::Archive, by_row(daemon.id), |_| Ok(server))
                .await
                .unwrap_err();

            let star = *star.lock().unwrap();
            assert_eq!(
                err.message,
                format!(
                    "NO refused; also undid 1 later change(s) on this message, which did not \
                     run: op {star} (set_flagged)"
                )
            );
            let changes: Vec<Change> = events.drain().into_iter().map(|(_, c)| c).collect();
            assert_eq!(
                changes,
                [Change::MutationsRolledBack(
                    mp_protocol::events::MutationsRolledBack {
                        account: "alice".to_string(),
                        failed: 1,
                    }
                )]
            );
            assert_eq!(
                daemon.ops(),
                [("set_flagged".to_string(), "failed".to_string())]
            );
            let row = read::find_by_id(&daemon.fx.store, id).unwrap().unwrap();
            assert_eq!(row.mailbox, "inbox");
            assert!(!row.is_flagged());
        }

        /// D3e: the later op the same refusal undid was patched by its own
        /// call, and no caller names the rows its undo put back, so every
        /// mailbox of the account gets a `reset` with its total after the
        /// rollback: Archive, which the row left again, and the Inbox, which
        /// holds it once more.
        #[tokio::test]
        async fn a_refused_settle_that_undid_a_later_op_resets_every_mailbox() {
            use crate::daemon::state::events::Event;
            use crate::daemon::state::ConnectionId;
            let daemon = seeded();
            let conn = ConnectionId(1);
            let mut events = daemon.canonical.subscribe(conn);
            daemon.canonical.bootstrap(conn);
            let log = Arc::default();
            let id = daemon.id;
            let server = FakeServer {
                meanwhile: Some(Box::new(move |store: &Store| {
                    let op = ServerOp::SetFlagged {
                        message_id: "<inbox-1@example.com>".to_string(),
                        mailbox: "Archive".to_string(),
                        flagged: true,
                        copy: None,
                    };
                    pending_ops::apply_set_flagged(
                        store,
                        "alice",
                        id,
                        true,
                        op,
                        pending_ops::Runner::Drain,
                    )
                    .unwrap()
                    .unwrap();
                })),
                refusal: Some("NO refused"),
                ..FakeServer::new("caller", &log, &daemon.fx.store)
            };

            daemon
                .call(Kind::Archive, by_row(daemon.id), |_| Ok(server))
                .await
                .unwrap_err();
            crate::daemon::list_patch::flush(&daemon.canonical, "alice");

            let patches: Vec<Value> = events
                .drain_lifecycle()
                .into_iter()
                .filter_map(|(_, event)| match event {
                    Event::Patch { payload } => Some(payload),
                    _ => None,
                })
                .collect();
            assert_eq!(
                patches,
                [
                    json!({"account": "alice", "mailbox": "archive", "total": 0,
                           "ops": [{"op": "reset"}]}),
                    json!({"account": "alice", "mailbox": "inbox", "total": 1,
                           "ops": [{"op": "reset"}]}),
                ]
            );
        }

        /// A settled archive announces the row's removal from the Inbox and
        /// the archive listing's invalidate once the server took it, then the
        /// `list.patch` pair that moves the row (D3b) and the
        /// `conversation.patch` pair that moves its conversation, and a refused one,
        /// whose rollback put the row back, announces no row (PERSO-286), only
        /// the `reset` of both mailboxes (D3g).
        #[tokio::test]
        async fn a_settled_move_announces_the_row_only_once_it_landed() {
            use crate::daemon::state::events::Event;
            use crate::daemon::state::ConnectionId;
            let daemon = seeded();
            let conn = ConnectionId(1);
            let mut events = daemon.canonical.subscribe(conn);
            daemon.canonical.bootstrap(conn);
            let log = Arc::default();
            let refusing = FakeServer {
                refusal: Some("NO refused"),
                ..FakeServer::new("caller", &log, &daemon.fx.store)
            };
            daemon
                .call(Kind::Archive, by_row(daemon.id), |_| Ok(refusing))
                .await
                .unwrap_err();
            crate::daemon::list_patch::flush(&daemon.canonical, "alice");
            let mut lists = Vec::new();
            let mut threads = Vec::new();
            for (_, event) in events.drain_lifecycle() {
                match event {
                    Event::Patch { payload } => lists.push(payload),
                    Event::ConversationPatch { payload } => threads.push(payload),
                    other => panic!("a refused settle announces no row: {other:?}"),
                }
            }
            // Only the `reset` of both mailboxes a window read during the
            // round trip needs, since it held the row in Archive (D3g).
            assert_eq!(
                lists,
                [
                    json!({"account": "alice", "mailbox": "inbox", "total": 1,
                           "ops": [{"op": "reset"}]}),
                    json!({"account": "alice", "mailbox": "archive", "total": 0,
                           "ops": [{"op": "reset"}]}),
                ]
            );
            let mut reset: Vec<&Value> = threads
                .iter()
                .filter(|patch| patch["ops"] == json!([{"op": "reset"}]))
                .map(|patch| &patch["mailbox"])
                .collect();
            reset.sort_by_key(|mailbox| mailbox.to_string());
            assert_eq!(
                (threads.len(), reset),
                (2, vec![&json!("archive"), &json!("inbox")])
            );

            let server = FakeServer::new("caller", &log, &daemon.fx.store);
            daemon
                .call(Kind::Archive, by_row(daemon.id), |_| Ok(server))
                .await
                .unwrap();
            // The patches come from the account's publisher, after the call.
            crate::daemon::list_patch::flush(&daemon.canonical, "alice");
            let (conversations, published): (Vec<Event>, Vec<Event>) = events
                .drain_lifecycle()
                .into_iter()
                .map(|(_, event)| event)
                .partition(|event| matches!(event, Event::ConversationPatch { .. }));
            let conversations: Vec<Value> = conversations
                .into_iter()
                .filter_map(|event| match event {
                    Event::ConversationPatch { payload } => Some(payload),
                    _ => None,
                })
                .collect();
            let [inbox, archive] = conversations.as_slice() else {
                panic!("one conversation patch per mailbox: {conversations:?}");
            };
            assert_eq!(
                *inbox,
                json!({"account": "alice", "mailbox": "inbox",
                       "ops": [{"op": "remove", "thread_id": "<inbox-1@example.com>"}]})
            );
            assert_eq!(
                (&archive["mailbox"], &archive["ops"][0]["op"]),
                (&json!("archive"), &json!("set"))
            );
            let row = &archive["ops"][0]["rows"][0];
            assert_eq!(
                (&row["member_ids"], &row["mailboxes"], &row["unread"]),
                (&json!([1]), &json!(["archive"]), &json!(1))
            );
            assert_eq!(
                published,
                [
                    Event::Remove {
                        resource: ResourceId::new("message:alice/inbox/1"),
                    },
                    Event::Invalidate {
                        resource: ResourceId::new("mailbox:alice/archive"),
                        scope: json!({"query": "list"}),
                    },
                    Event::Patch {
                        payload: json!({
                            "account": "alice",
                            "mailbox": "inbox",
                            "total": 0,
                            "ops": [{"op": "remove", "id": 1, "ord": [1784538000, 1]}],
                        }),
                    },
                    Event::Patch {
                        payload: json!({
                            "account": "alice",
                            "mailbox": "archive",
                            "total": 1,
                            "ops": [{"op": "insert", "row": {
                                "id": 1,
                                "key": "inbox-1@example.com",
                                "ord": [1784538000, 1],
                                "date_display": "Mon, 20 Jul 2026 09:00:00 +0000",
                                "from": "Organizer <me@example.com>",
                                "to": "a@example.com",
                                "subject": "Receipt",
                                "flags": {},
                            }}],
                        }),
                    },
                ]
            );
        }

        /// One read of an account whose runtime is up, run on this thread.
        type Read = fn(&[AccountConfig]) -> Result<Value, RpcError>;

        /// Every read method that answers from the store alone, by name.
        fn reads() -> [(&'static str, Read); 7] {
            fn at() -> Value {
                json!({"account": "alice", "id": "inbox/1"})
            }
            [
                ("message.thread", |accounts| thread(&at(), accounts)),
                // The seeded message is plain text: the refusal comes after
                // the store lookups the read makes, which are what is counted.
                ("message.html", |accounts| {
                    match html(&at(), accounts, false) {
                        Err(e) if e.message.contains("carries no HTML") => Ok(Value::Null),
                        other => other,
                    }
                }),
                ("message.attachments", |accounts| {
                    attachments(&at(), accounts)
                }),
                ("message.search", |accounts| {
                    search(&json!({"account": "alice", "query": "Receipt"}), accounts)
                }),
                ("message.list", |accounts| {
                    let listing = json!({"account": "alice", "mailbox": "inbox", "limit": 20});
                    list_read(&listing, accounts)?.run()
                }),
                ("message.list_conversations", |accounts| {
                    let listing = json!({"account": "alice", "mailbox": "inbox"});
                    let ListRead {
                        name,
                        mailbox,
                        path,
                        ..
                    } = list_read(&listing, accounts)?;
                    read_conversations(&name, &mailbox, &path).map(|_| Value::Null)
                }),
                ("mailbox.list", |accounts| {
                    crate::daemon::methods::mailbox::list(&json!({"account": "alice"}), accounts)
                }),
            ]
        }

        /// The store connections each read opened and the statements it
        /// prepared in a second sweep over every read: the first may fill a
        /// cache, and a cache too small for all of them has evicted a read's
        /// statements by the time it comes round again.
        fn second_runs(daemon: &Seeded) -> Vec<(&'static str, u64, u64)> {
            let accounts = daemon.snapshot.accounts.to_vec();
            for (method, read) in reads() {
                read(&accounts).unwrap_or_else(|e| panic!("{method} failed: {e:?}"));
            }
            reads()
                .into_iter()
                .map(|(method, read)| {
                    let (opens, prepares) = crate::store::counters::on_this_thread();
                    read(&accounts).unwrap_or_else(|e| panic!("{method} failed: {e:?}"));
                    let (opens_after, prepares_after) = crate::store::counters::on_this_thread();
                    (method, opens_after - opens, prepares_after - prepares)
                })
                .collect()
        }

        /// A read on an account whose runtime is up borrows a connection of
        /// the runtime's read pool: no request opens a store of its own, so
        /// none pays the open's validation and none leaves a descriptor
        /// behind (SQLite keeps a closed connection's descriptor while
        /// another connection of the process holds a lock on the file).
        #[test]
        fn a_read_borrows_the_runtimes_pool_and_opens_no_store() {
            crate::store::counters::arm();
            let daemon = seeded();
            let opened: Vec<_> = second_runs(&daemon)
                .into_iter()
                .filter(|(_, opens, _)| *opens > 0)
                .map(|(method, opens, _)| format!("{method} opened {opens}"))
                .collect();
            assert!(opened.is_empty(), "{opened:?}");
        }

        /// A pooled connection keeps the statements it prepared: a read run
        /// again prepares nothing.
        #[test]
        fn a_read_run_again_prepares_no_statement() {
            crate::store::counters::arm();
            let daemon = seeded();
            let prepared: Vec<_> = second_runs(&daemon)
                .into_iter()
                .filter(|(_, _, prepares)| *prepares > 0)
                .map(|(method, _, prepares)| format!("{method} prepared {prepares}"))
                .collect();
            assert!(prepared.is_empty(), "{prepared:?}");
        }

        /// A mutation names the server folder its message sits in from the
        /// catalogue on the store it writes through: a read pool that stayed
        /// busy cannot turn a folder found on the server into the configured
        /// name, which would queue a flag change (or a MOVE) on a folder that
        /// does not exist. Mark-read, because a move already fails earlier on
        /// a busy pool, at its destination.
        #[tokio::test]
        async fn a_mutation_names_the_catalogues_folder_while_the_pool_is_busy() {
            let daemon = seeded();
            let id = daemon.fx.ingest_plain("archive", 1, "Kept");
            super::super::super::pooled::list_archives(&daemon.fx.store);

            let _busy = super::super::super::pooled::busy(daemon.fx.store.path());
            let mut params = by_row(id);
            params["read"] = json!(true);
            params["settle"] = json!(false);
            daemon.call(Kind::SetRead, params, no_server).await.unwrap();

            let payload: String = daemon
                .fx
                .store
                .conn()
                .query_row(
                    "SELECT payload FROM pending_ops ORDER BY id DESC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(payload.contains("\"Archives\""), "{payload}");
        }

        /// Opus Q2: a flag write that leaves the row's flags as they were
        /// publishes no `list.patch`; the one that changes them does.
        #[tokio::test]
        async fn a_flag_write_that_changes_nothing_publishes_no_list_patch() {
            use crate::daemon::state::events::Event;
            use crate::daemon::state::ConnectionId;
            let daemon = seeded();
            let conn = ConnectionId(1);
            let mut events = daemon.canonical.subscribe(conn);
            daemon.canonical.bootstrap(conn);
            events.drain_all();
            let write = |key: &str, value: bool| {
                let mut params = by_row(daemon.id);
                params[key] = json!(value);
                params["settle"] = json!(false);
                params
            };
            let patches = |events: &mut crate::daemon::state::EventQueue| {
                crate::daemon::list_patch::flush(&daemon.canonical, "alice");
                events
                    .drain_all()
                    .into_iter()
                    .filter(|(_, event)| matches!(event, Event::Patch { .. }))
                    .count()
            };

            // The row was ingested unread and unstarred.
            let unread = write("read", false);
            daemon.call(Kind::SetRead, unread, no_server).await.unwrap();
            assert_eq!(patches(&mut events), 0, "an unread row marked unread");
            let star = write("flagged", true);
            daemon.call(Kind::SetFlag, star, no_server).await.unwrap();
            assert_eq!(patches(&mut events), 1, "a star");
            let star = write("flagged", true);
            daemon.call(Kind::SetFlag, star, no_server).await.unwrap();
            assert_eq!(patches(&mut events), 0, "a starred row starred again");
        }

        /// PERSO-241 through the daemon: the TUI stars a message
        /// (`settle: false`) and an agent's `mp mail archive` follows inside the
        /// drainer's debounce. The archive asks for the drain, waits for it,
        /// and reaches the server after the star, each op once.
        #[tokio::test]
        async fn a_settled_mutation_reaches_the_server_after_an_older_queued_op() {
            let daemon = seeded();
            let mut star = by_row(daemon.id);
            star["flagged"] = json!(true);
            star["settle"] = json!(false);
            daemon.call(Kind::SetFlag, star, no_server).await.unwrap();
            let mut requests = daemon.runtime.drain_requests();
            requests.borrow_and_update();
            let log = Arc::default();
            let server = FakeServer::new("caller", &log, &daemon.fx.store);

            let archive = daemon.call(Kind::Archive, by_row(daemon.id), |_| Ok(server));
            // The account's drainer, on a store connection of its own. Bounded,
            // so an archive that never asks still lets it run and the test
            // fail on the order rather than hang.
            let drain_store = Store::open(daemon.fx.store.path()).unwrap();
            let mut drainer = FakeServer::new("drain", &log, &daemon.fx.store);
            let drained = async {
                let _ = tokio::time::timeout(Duration::from_secs(2), requests.changed()).await;
                pending_ops::drain(
                    &drain_store,
                    &daemon.fx.blobs,
                    "alice",
                    &mut drainer,
                    crate::outbox::unix_now(),
                )
                .await
            };
            let (archived, drained) = tokio::join!(archive, drained);

            archived.unwrap();
            assert_eq!(drained.unwrap().completed, 1);
            assert_eq!(*log.lock().unwrap(), ["drain set_flagged", "caller move"]);
            assert!(daemon.ops().is_empty());
            let row = read::find_by_id(&daemon.fx.store, daemon.id)
                .unwrap()
                .unwrap();
            assert_eq!(row.mailbox, "archive");
            assert!(row.is_flagged());
        }

        /// A star a caller left `settling` when it died (a daemon killed
        /// mid-settle) goes back to the drain before the next settle on the
        /// message opens its scope. Once that scope is open no drain recovers
        /// it, and the archive waited out its whole patience for an op nobody
        /// ran, then refused (PERSO-241).
        #[tokio::test]
        async fn a_settle_hands_back_an_op_a_dead_caller_left_settling_first() {
            let daemon = seeded();
            {
                let dead = pending_ops::SettleScope::open(&daemon.fx.store);
                let star = ServerOp::SetFlagged {
                    message_id: "<inbox-1@example.com>".to_string(),
                    mailbox: "INBOX".to_string(),
                    flagged: true,
                    copy: None,
                };
                pending_ops::apply_set_flagged(
                    &daemon.fx.store,
                    "alice",
                    daemon.id,
                    true,
                    star,
                    pending_ops::Runner::Caller(&dead),
                )
                .unwrap()
                .unwrap();
            }
            assert_eq!(
                daemon.ops(),
                [("set_flagged".to_string(), "settling".to_string())]
            );
            let mut requests = daemon.runtime.drain_requests();
            requests.borrow_and_update();
            let log = Arc::default();
            let server = FakeServer::new("caller", &log, &daemon.fx.store);

            let archive = daemon.call_within(
                Duration::from_secs(2),
                Kind::Archive,
                by_row(daemon.id),
                |_| Ok(server),
            );
            let drain_store = Store::open(daemon.fx.store.path()).unwrap();
            let mut drainer = FakeServer::new("drain", &log, &daemon.fx.store);
            let drained = async {
                let _ = tokio::time::timeout(Duration::from_secs(2), requests.changed()).await;
                pending_ops::drain(
                    &drain_store,
                    &daemon.fx.blobs,
                    "alice",
                    &mut drainer,
                    crate::outbox::unix_now(),
                )
                .await
            };
            let (archived, drained) = tokio::join!(archive, drained);

            archived.unwrap();
            assert_eq!(drained.unwrap().completed, 1);
            assert_eq!(*log.lock().unwrap(), ["drain set_flagged", "caller move"]);
            assert!(daemon.ops().is_empty());
        }

        /// A sync tick holds the account's turn for its whole body, and a star
        /// the TUI queued after the tick's head drain waits for its tail
        /// drain. That wait is the tick's: the archive behind the star spends
        /// none of its patience on it and reaches the server after the star,
        /// where it used to refuse once its patience ran out mid-tick
        /// (PERSO-241).
        #[tokio::test]
        async fn a_tick_holding_the_turn_spends_none_of_the_settle_patience() {
            use crate::daemon::runtime::account::{off_thread, BodyHook, DrainHook, TickKind};
            use std::path::PathBuf;
            use std::sync::OnceLock;

            let log: Arc<Mutex<Vec<String>>> = Arc::default();
            // The store and the blob root, known once the daemon is seeded.
            let paths: Arc<OnceLock<(PathBuf, PathBuf)>> = Arc::default();
            // The body passes it on the one permit opened up front, which
            // records that the tick is inside its body (PERSO-222).
            let entered = Arc::new(crate::gate::Gate::new());
            entered.open(1);
            let drain: DrainHook = {
                let (log, paths) = (Arc::clone(&log), Arc::clone(&paths));
                Arc::new(move |_ctx| {
                    let (log, paths) = (Arc::clone(&log), Arc::clone(&paths));
                    async move {
                        let (store, blobs) = paths.get().cloned().expect("seeded");
                        off_thread("the test drain", move || async move {
                            let store = Store::open(&store).unwrap();
                            let mut drainer = FakeServer::new("drain", &log, &store);
                            pending_ops::drain(
                                &store,
                                &BlobStore::new(blobs),
                                "alice",
                                &mut drainer,
                                crate::outbox::unix_now(),
                            )
                            .await
                            .unwrap();
                        })
                        .await
                        .unwrap();
                        String::new()
                    }
                    .boxed()
                })
            };
            // A body that holds the turn five times the archive's patience.
            let body: BodyHook = {
                let entered = Arc::clone(&entered);
                Arc::new(move |_ctx| {
                    let entered = Arc::clone(&entered);
                    async move {
                        entered.pass().await;
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                        Ok(())
                    }
                    .boxed()
                })
            };
            let daemon = seeded_with(TickHooks {
                outbox: Arc::new(|_ctx| async { String::new() }.boxed()),
                mutations: drain,
                body,
            });
            paths
                .set((
                    daemon.fx.store.path().to_path_buf(),
                    daemon.fx.blobs.root().to_path_buf(),
                ))
                .unwrap();
            let server = FakeServer::new("caller", &log, &daemon.fx.store);
            let mut star = by_row(daemon.id);
            star["flagged"] = json!(true);
            star["settle"] = json!(false);

            let mutations = async {
                entered.arrived(1).await;
                daemon.call(Kind::SetFlag, star, no_server).await.unwrap();
                daemon
                    .call_within(
                        Duration::from_millis(300),
                        Kind::Archive,
                        by_row(daemon.id),
                        |_| Ok(server),
                    )
                    .await
            };
            let (tick, archived) = tokio::join!(daemon.runtime.tick(TickKind::Quick), mutations);

            assert_eq!(tick.error, None);
            archived.unwrap();
            assert_eq!(*log.lock().unwrap(), ["drain set_flagged", "caller move"]);
            assert!(daemon.ops().is_empty(), "{:?}", daemon.ops());
            let row = read::find_by_id(&daemon.fx.store, daemon.id)
                .unwrap()
                .unwrap();
            assert_eq!(row.mailbox, "archive");
            assert!(row.is_flagged());
        }

        /// The account's login, as the login gate answers it while it holds a
        /// refusal: every op fails before the server is asked about it.
        struct RefusedLogin;

        impl OpExecutor for RefusedLogin {
            async fn execute(&mut self, _op: &ServerOp) -> anyhow::Result<()> {
                Err(crate::login_gate::LoginRejected::new(
                    mp_protocol::account::RejectedLogin::Imap,
                    "no response: LOGIN failed.".into(),
                )
                .into())
            }
        }

        /// PERSO-296: a star the TUI queued is held behind a refused login,
        /// with no attempt spent, and `mp mail archive` follows on the message.
        /// No drain can run the star until the password is set, so the
        /// archive fails at once, naming the refused login and its fix, and
        /// leaves the star queued. It used to wait out its whole patience for
        /// the star and then say only that it had not reached the server.
        /// Once the refusal is cleared the same archive waits for the drain
        /// and lands after the star.
        #[tokio::test]
        async fn a_settle_behind_an_op_held_by_a_refused_login_fails_at_once_and_names_it() {
            let mut account = AccountConfig {
                name: "alice".to_string(),
                ..Default::default()
            };
            // A login of its own: the gate is one list for the whole process.
            account.imap.host = "held-settle.example.test".to_string();
            account.imap.username = "alice".to_string();
            let login = crate::login_gate::Login::of_mail(&account).unwrap();
            let idle = || -> crate::daemon::runtime::account::DrainHook {
                Arc::new(|_ctx| async { String::new() }.boxed())
            };
            let daemon = seeded_as(
                account,
                TickHooks {
                    outbox: idle(),
                    mutations: idle(),
                    body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
                },
            );
            let mut star = by_row(daemon.id);
            star["flagged"] = json!(true);
            star["settle"] = json!(false);
            daemon.call(Kind::SetFlag, star, no_server).await.unwrap();
            crate::login_gate::refuse_for_test(login.clone());
            let held = pending_ops::drain(
                &daemon.fx.store,
                &daemon.fx.blobs,
                "alice",
                &mut RefusedLogin,
                crate::outbox::unix_now(),
            )
            .await
            .unwrap();
            assert_eq!((held.failed, held.still_open), (0, 1));
            let log = Arc::default();

            let started = std::time::Instant::now();
            let server = FakeServer::new("caller", &log, &daemon.fx.store);
            let err = tokio::time::timeout(
                Duration::from_secs(3),
                daemon.call(Kind::Archive, by_row(daemon.id), |_| Ok(server)),
            )
            .await
            .expect("the archive waited on an op no drain can run")
            .unwrap_err();

            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(
                err.message.contains(&format!(
                    "is still queued: {}; nothing was changed",
                    crate::login_gate::rejected_detail(
                        "alice",
                        mp_protocol::account::RejectedLogin::Imap,
                        None
                    )
                )),
                "{}",
                err.message
            );
            assert!(log.lock().unwrap().is_empty(), "{:?}", log.lock().unwrap());
            assert_eq!(
                daemon.ops(),
                [("set_flagged".to_string(), "queued".to_string())]
            );
            let queued = pending_ops::queued_ops(&daemon.fx.store, "alice").unwrap();
            assert_eq!(queued[0].attempts, 0);
            assert!(
                queued[0]
                    .last_error
                    .as_deref()
                    .is_some_and(|e| e.contains("IMAP login failed")),
                "{:?}",
                queued[0].last_error
            );
            let row = read::find_by_id(&daemon.fx.store, daemon.id)
                .unwrap()
                .unwrap();
            assert_eq!(row.mailbox, "inbox", "the archive was undone");
            assert!(row.is_flagged(), "the held star stands");

            crate::login_gate::forget(&login);
            let mut requests = daemon.runtime.drain_requests();
            requests.borrow_and_update();
            let server = FakeServer::new("caller", &log, &daemon.fx.store);
            let archive = daemon.call(Kind::Archive, by_row(daemon.id), |_| Ok(server));
            let drain_store = Store::open(daemon.fx.store.path()).unwrap();
            let mut drainer = FakeServer::new("drain", &log, &daemon.fx.store);
            let drained = async {
                let _ = tokio::time::timeout(Duration::from_secs(2), requests.changed()).await;
                pending_ops::drain(
                    &drain_store,
                    &daemon.fx.blobs,
                    "alice",
                    &mut drainer,
                    crate::outbox::unix_now(),
                )
                .await
            };
            let (archived, drained) = tokio::join!(archive, drained);

            archived.unwrap();
            assert_eq!(drained.unwrap().completed, 1);
            assert_eq!(*log.lock().unwrap(), ["drain set_flagged", "caller move"]);
            assert!(daemon.ops().is_empty());
        }
    }

    /// Each store read of a message waits for a busy read pool off the
    /// runtime's one worker, in the pool's checkout or on the blocking pool:
    /// the task beside it runs, and the read answers the pool's error once
    /// its wait ran out.
    #[test]
    fn a_message_read_waits_for_a_busy_pool_off_the_runtime_thread() {
        use super::super::pooled;
        let row = json!({"account": "alice", "row_id": 1});
        let reads = [
            ("message.get", row.clone()),
            (
                mp_protocol::attachment::METHOD_MESSAGE_ATTACHMENTS,
                row.clone(),
            ),
            ("message.thread", row.clone()),
            (mp_protocol::rendition::METHOD_MESSAGE_HTML, row.clone()),
            (
                "message.search",
                json!({"account": "alice", "query": "Receipt"}),
            ),
            ("message.invite", row),
            (
                "message.list",
                json!({"account": "alice", "mailbox": "inbox"}),
            ),
        ];
        let mut held = Vec::new();
        for (name, params) in reads {
            let (ran, answer) = pooled::while_busy(move || async move {
                let config = pooled::config(vec![AccountConfig {
                    name: "alice".to_string(),
                    ..Default::default()
                }]);
                let spec = MethodSpec::new(name, MethodKind::Query, 1);
                let method: Box<dyn Method> = if name == "message.invite" {
                    Box::new(MessageInviteMethod { spec, config })
                } else {
                    let (fetcher, _) = super::super::super::server_copies::tests::counting(b"raw");
                    let copies = Arc::new(ServerCopies::new(fetcher));
                    let announce: super::super::message_body::Announce = Arc::new(|_, _| {});
                    let bodies = Arc::new(super::super::message_body::BodyFetches::new(
                        Arc::clone(&copies),
                        announce,
                    ));
                    Box::new(MessageReadMethod {
                        spec,
                        config,
                        copies,
                        bodies,
                    })
                };
                method
                    .call(&pooled::ctx(), params, CancelToken::new())
                    .await
                    .map(|_| ())
            });
            assert_eq!(
                answer.map_err(|e| e.code()),
                Err(-32603),
                "{name} on a busy pool"
            );
            if !ran {
                held.push(name);
            }
        }
        assert!(
            held.is_empty(),
            "{held:?} held the runtime's thread while they waited"
        );
    }

    /// A materialised attachment, HTML or Markdown rendition reads its row
    /// from the read pool and waits for a busy pool on the blocking pool.
    #[test]
    fn a_materialise_waits_for_a_busy_pool_off_the_runtime_thread() {
        use super::super::pooled;
        let names = [
            "message.materialise_attachment",
            "message.materialise_html",
            "message.materialise_markdown",
        ];
        for name in names {
            let (ran, answer) = pooled::while_busy(move || async move {
                let (fetcher, _) = super::super::super::server_copies::tests::counting(b"raw");
                let method = MessageHandleMethod {
                    spec: MethodSpec::new(name, MethodKind::Query, 1),
                    config: pooled::config(vec![AccountConfig {
                        name: "alice".to_string(),
                        ..Default::default()
                    }]),
                    handles: Arc::new(HandleTable::new(std::time::Duration::from_secs(60))),
                    copies: Arc::new(ServerCopies::new(fetcher)),
                };
                let params = json!({"account": "alice", "row_id": 1, "index": 0});
                method
                    .call(&pooled::ctx(), params, CancelToken::new())
                    .await
                    .map(|_| ())
            });
            assert!(ran, "{name} held the runtime's thread while it waited");
            assert_eq!(
                answer.map_err(|e| e.code()),
                Err(-32603),
                "{name} on a busy pool"
            );
        }
    }

    /// The streamed listings resolve their mailbox against the catalogue,
    /// read from the read pool, and wait for a busy pool on the blocking
    /// pool as the listing itself does.
    #[test]
    fn a_streamed_listing_waits_for_a_busy_pool_off_the_runtime_thread() {
        use super::super::pooled;
        let names = [
            "message.list_stream",
            mp_protocol::listing::METHOD_MESSAGE_LIST_CONVERSATIONS,
        ];
        for name in names {
            let (ran, answer) = pooled::while_busy(move || async move {
                let config = pooled::config(vec![AccountConfig {
                    name: "alice".to_string(),
                    ..Default::default()
                }]);
                let operations = Arc::new(OperationRegistry::new());
                let method: Box<dyn Method> = if name == "message.list_stream" {
                    Box::new(MessageListStream {
                        config,
                        operations,
                        chunk_bytes: ROWS_CHUNK_BYTES,
                    })
                } else {
                    Box::new(MessageListConversations {
                        config,
                        operations,
                        chunk_bytes: ROWS_CHUNK_BYTES,
                    })
                };
                let params = json!({"account": "alice", "mailbox": "inbox"});
                method
                    .call(&pooled::ctx(), params, CancelToken::new())
                    .await
                    .map(|_| ())
            });
            assert!(ran, "{name} held the runtime's thread while it waited");
            assert_eq!(
                answer.map_err(|e| e.code()),
                Err(-32603),
                "{name} on a busy pool"
            );
        }
    }

    /// The reads behind opening one message: what `message.get` touches on
    /// disk for what it was asked.
    mod opening {
        use serde_json::{json, Value};

        use crate::config::AccountConfig;
        use crate::ingest::{ingest_message, IngestInput};
        use crate::store::blobs::reads;
        use crate::store::{BlobStore, Store};

        const RAW: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: me@example.com\r\n\
Subject: Opened\r\n\
Date: Wed, 12 Nov 2025 09:00:00 +0100\r\n\
Message-ID: <opened@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
The body a reader opens.\r\n";

        /// One account's store under a temp data root, holding [`RAW`] in
        /// its inbox with its raw message, as an IMAP sync stores it.
        struct Stored {
            _data: crate::config::test_env::DataDirOverride,
            _root: tempfile::TempDir,
            accounts: Vec<AccountConfig>,
            row_id: i64,
        }

        /// An HTML message with a text alternative and an attachment, as a
        /// newsletter or a reply with a file arrives, under `id` as its
        /// `Message-ID` and in its markup, so each test stores bytes of its
        /// own and no other test's rendition can stand in for its own.
        fn html_raw(id: &str) -> Vec<u8> {
            format!(
                "From: Alice <alice@example.com>\r\n\
To: me@example.com\r\n\
Subject: Rendered\r\n\
Date: Wed, 12 Nov 2025 09:00:00 +0100\r\n\
Message-ID: <{id}@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/alternative; boundary=\"inner\"\r\n\
\r\n\
--inner\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
The text of {id}.\r\n\
--inner\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>The markup of {id}.</p>\r\n\
--inner--\r\n\
--outer\r\n\
Content-Type: application/pdf; name=\"report.pdf\"\r\n\
Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQKJcfsj6IK\r\n\
--outer--\r\n"
            )
            .into_bytes()
        }

        fn stored() -> Stored {
            stored_raw(RAW)
        }

        /// A plain-text message under `id`, bytes of its own for each test.
        fn plain_raw(id: &str) -> Vec<u8> {
            format!(
                "From: Alice <alice@example.com>\r\n\
Subject: Plain\r\n\
Message-ID: <{id}@example.com>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Only the text of {id}.\r\n"
            )
            .into_bytes()
        }

        /// [`stored`] with `raw` as the one message.
        fn stored_raw(raw: &[u8]) -> Stored {
            let root = tempfile::tempdir().expect("tempdir");
            let data = crate::config::test_env::DataDirOverride::set(root.path());
            let row_id = ingest("tum", raw, 7);
            Stored {
                _data: data,
                _root: root,
                accounts: vec![account("tum")],
                row_id,
            }
        }

        fn account(name: &str) -> AccountConfig {
            AccountConfig {
                name: name.to_string(),
                ..Default::default()
            }
        }

        /// Store `raw` in the inbox of `account` under `uid`, with its raw
        /// message as an IMAP sync stores it, under the data root in force;
        /// its row id.
        fn ingest(account: &str, raw: &[u8], uid: i64) -> i64 {
            crate::config::create_private_dir_all(crate::config::account_dir(account))
                .expect("dir");
            let store = Store::open_account(account).expect("the store");
            let blobs = BlobStore::new(crate::config::blobs_dir(account));
            let email = crate::parse::parse_rfc822_to_fetched_email(raw).expect("parses");
            ingest_message(
                &store,
                &blobs,
                &IngestInput {
                    account,
                    mailbox: "inbox",
                    uid,
                    email: &email,
                    raw: Some(raw),
                },
            )
            .expect("ingests")
            .row_id
        }

        /// `message.html` of `row_id` in `account`, and the blobs it read.
        fn html_of(
            accounts: &[AccountConfig],
            account: &str,
            row_id: i64,
        ) -> (Result<String, super::super::RpcError>, usize) {
            html_under(accounts, account, row_id, false)
        }

        /// [`html_of`] under `[reader] remote_images = remote_images`.
        fn html_under(
            accounts: &[AccountConfig],
            account: &str,
            row_id: i64,
            remote_images: bool,
        ) -> (Result<String, super::super::RpcError>, usize) {
            let before = reads::on_this_thread();
            let answer = super::super::html(
                &json!({"account": account, "row_id": row_id}),
                accounts,
                remote_images,
            )
            .map(|answer| answer["html"].as_str().expect("the markup").to_string());
            (answer, reads::on_this_thread() - before)
        }

        /// A body leg whose server is never reached: every test row holds
        /// its body.
        fn fetches() -> std::sync::Arc<super::super::super::message_body::BodyFetches> {
            let (fetcher, _) = crate::daemon::server_copies::tests::counting(b"raw");
            let copies =
                std::sync::Arc::new(crate::daemon::server_copies::ServerCopies::new(fetcher));
            let announce: super::super::super::message_body::Announce =
                std::sync::Arc::new(|_, _| {});
            std::sync::Arc::new(super::super::super::message_body::BodyFetches::new(
                copies, announce,
            ))
        }

        impl Stored {
            /// The row's address with the parameters of `extra`.
            fn params(&self, extra: Value) -> Value {
                let mut params = json!({"account": "tum", "row_id": self.row_id});
                for (key, value) in extra.as_object().expect("an object") {
                    params[key] = value.clone();
                }
                params
            }

            /// `message.get` of the row with the parameters of `extra`, and
            /// the blobs it read.
            async fn get(&self, extra: Value) -> (Value, usize) {
                let fetches = fetches();
                let leg = super::super::super::message_body::BodyLeg {
                    secrets: Default::default(),
                    fetches: &fetches,
                };
                let params = self.params(extra);
                let before = reads::on_this_thread();
                let presets = crate::config::default_note_presets();
                let answer = super::super::get(&params, &self.accounts, &presets, leg)
                    .await
                    .expect("message.get answers");
                (answer, reads::on_this_thread() - before)
            }

            /// `message.html` of the row as the dispatcher runs it, with the
            /// parameters of `extra`.
            async fn html(&self, extra: Value) -> Result<Value, super::super::RpcError> {
                let fetches = fetches();
                let leg = super::super::super::message_body::BodyLeg {
                    secrets: Default::default(),
                    fetches: &fetches,
                };
                super::super::html_or_text(&self.params(extra), &self.accounts, false, leg).await
            }
        }

        /// Under `text_fallback` a message with no markup answers its text,
        /// under the request's `body_limit`, rather than the refusal, so a
        /// reader opens it in one request (D4); without the key the refusal
        /// stands, and a message with markup answers its rendition alone.
        #[tokio::test]
        async fn a_plain_message_under_text_fallback_answers_its_text() {
            let fx = stored_raw(&plain_raw("fallback"));
            let answer = fx
                .html(json!({"text_fallback": true}))
                .await
                .expect("the text");
            assert_eq!(answer["row_id"], fx.row_id);
            assert_eq!(answer["html"], "", "{answer}");
            assert_eq!(answer["bytes"], 0, "{answer}");
            let body = answer["text"]["body"].as_str().expect("the body");
            assert!(body.contains("Only the text of fallback."), "{answer}");
            assert!(answer["text"].get("body_truncated").is_none(), "{answer}");

            let capped = fx
                .html(json!({"text_fallback": true, "body_limit": 4}))
                .await
                .expect("the capped text");
            assert_eq!(capped["text"]["body_truncated"], true, "{capped}");
            assert!(capped["text"]["body"].as_str().expect("a head").len() <= 4);

            let refused = fx.html(json!({})).await.expect_err("no HTML to render");
            assert_eq!(refused.code, -32602, "{}", refused.message);
            drop(fx);

            let fx = stored_raw(&html_raw("fallback-markup"));
            let answer = fx
                .html(json!({"text_fallback": true}))
                .await
                .expect("the rendition");
            assert!(answer["html"]
                .as_str()
                .expect("markup")
                .contains("The markup of"));
            assert!(answer.get("text").is_none(), "{answer}");
        }

        /// The first `message.html` of a row, which reads its blobs and
        /// parses its markup, runs off the calling thread as the other large
        /// reads do; the repeat, which the markup cache answers, reads no
        /// blob at all (D4).
        #[tokio::test]
        async fn a_first_html_request_reads_its_blobs_off_the_calling_thread() {
            let fx = stored_raw(&html_raw("off-thread"));
            for call in ["first", "repeat"] {
                let before = reads::on_this_thread();
                let answer = fx.html(json!({})).await.expect("the rendition");
                let read = reads::on_this_thread() - before;
                assert_eq!(read, 0, "blobs read on this thread by the {call} call");
                let markup = answer["html"].as_str().expect("the markup");
                assert!(markup.contains("The markup of off-thread."), "{answer}");
            }
        }

        /// A request for the headers alone reads no blob: the body it would
        /// drop from the answer is not read from disk in the first place,
        /// and the headers are the ones the whole answer carries.
        #[tokio::test]
        async fn a_headers_only_get_reads_no_blob() {
            let fx = stored();
            let (headers, read) = fx.get(json!({"body": false})).await;
            assert_eq!(read, 0, "blobs read for the headers alone: {headers}");
            assert!(headers.get("body").is_none(), "{headers}");

            let (whole, read) = fx.get(json!({})).await;
            assert_eq!(whole["body"], "The body a reader opens.\r\n", "{whole}");
            assert_eq!(read, 1, "the body is one blob read");
            for key in [
                "selector",
                "subject",
                "from",
                "date",
                "flags",
                "attachments",
            ] {
                assert_eq!(headers[key], whole[key], "{key}");
            }
        }

        /// Set the note `preset` on `message_id` of `tum`, in the notes file
        /// of the data root in force; the note as the file keeps it.
        fn set_note(message_id: &str, preset: &str) -> mp_protocol::note::Note {
            use super::super::super::super::notes::{self, Content, NoteKey, Target};
            let target = Target::Mail {
                on: NoteKey::message("tum", message_id),
                mailbox: Some("inbox".to_string()),
                from: "Alice <alice@example.com>".to_string(),
                to: "me@example.com".to_string(),
                subject: "Bericht".to_string(),
            };
            let content = Content {
                preset: Some(preset.to_string()),
                text: Some("say yes".to_string()),
            };
            notes::set(
                &notes::path(),
                &[target],
                &content,
                "2026-12-11T10:00:00Z",
                &mut |_| {},
            )
            .expect("the note is set")
            .remove(0)
        }

        /// `note: true` answers the note on the message, as `note.get`
        /// resolves it, and its preset's label, so a reader opening a noted
        /// message sends one request (D4).
        #[tokio::test]
        async fn a_get_with_note_answers_the_note_and_its_label() {
            let fx = stored();
            let (headers, _) = fx.get(json!({"body": false})).await;
            let message_id = headers["message_id"].as_str().expect("a Message-ID");
            let set = set_note(message_id, "r");

            let (answer, _) = fx.get(json!({"note": true, "body_limit": 4})).await;
            let note: mp_protocol::note::Note =
                serde_json::from_value(answer["note"].clone()).expect("a note");
            assert_eq!(note.id, set.id, "{answer}");
            assert_eq!(note.text, "say yes");
            assert!(!note.orphaned, "the message is stored: {answer}");
            assert_eq!(note.selector.as_deref(), headers["selector"].as_str());
            assert_eq!(answer["note_label"], "Reply", "{answer}");
            assert_eq!(answer["body_truncated"], true, "the body keeps its cap");
        }

        /// The note is read off the calling thread, as `note.get` reads it:
        /// a `message.get` with `note: true` opens and prepares on the
        /// runtime's thread what one without it does.
        #[tokio::test]
        async fn a_get_with_note_reads_the_note_off_the_calling_thread() {
            crate::store::counters::arm();
            let fx = stored();
            let (headers, _) = fx.get(json!({"body": false})).await;
            let message_id = headers["message_id"].as_str().expect("a Message-ID");
            set_note(message_id, "r");
            let on_thread = crate::store::counters::on_this_thread;

            let before = on_thread();
            let (plain, _) = fx.get(json!({})).await;
            let after_plain = on_thread();
            let (noted, _) = fx.get(json!({"note": true})).await;
            let after_noted = on_thread();
            assert!(plain.get("note").is_none(), "{plain}");
            assert_eq!(noted["note_label"], "Reply", "{noted}");
            let plain = (after_plain.0 - before.0, after_plain.1 - before.1);
            let noted = (after_noted.0 - after_plain.0, after_noted.1 - after_plain.1);
            assert_eq!(noted, plain, "opens and prepares on this thread");
        }

        /// Without `note`, the answer has neither key, as every older
        /// client reads it; with it, a message with no note answers `null`
        /// and no label.
        #[tokio::test]
        async fn the_note_keys_answer_only_when_asked() {
            let fx = stored();
            let (plain, _) = fx.get(json!({})).await;
            assert!(plain.get("note").is_none(), "{plain}");
            assert!(plain.get("note_label").is_none(), "{plain}");

            let (none, _) = fx.get(json!({"note": true})).await;
            assert_eq!(none["note"], Value::Null, "{none}");
            assert!(none.get("note_label").is_none(), "{none}");
            assert_eq!(none["body"], plain["body"]);
        }

        /// Asking for the same message's HTML again reads no blob, so it
        /// parses nothing, and answers the same rendition.
        #[test]
        fn a_repeat_html_request_reads_no_blob() {
            let fx = stored_raw(&html_raw("repeat"));
            let (first, read) = html_of(&fx.accounts, "tum", fx.row_id);
            let first = first.expect("the rendition");
            assert!(first.contains("The markup of repeat."), "{first}");
            assert_eq!(read, 1, "the first request reads the raw message");

            let (again, read) = html_of(&fx.accounts, "tum", fx.row_id);
            assert_eq!(again.expect("the rendition"), first);
            assert_eq!(read, 0, "blobs read by the repeat request");
        }

        /// A one-pixel PNG.
        const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

        /// A `multipart/related` message under `id` whose markup shows an
        /// image by `cid:`, as an Outlook signature arrives.
        fn cid_raw(id: &str) -> Vec<u8> {
            format!(
                "From: Alice <alice@example.com>\r\n\
Subject: Logo\r\n\
Message-ID: <{id}@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/related; boundary=\"B\"\r\n\
\r\n\
--B\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>The logo of {id}.</p><p><img src=\"cid:logo@x\"></p>\r\n\
--B\r\n\
Content-Type: image/png; name=\"logo.png\"\r\n\
Content-ID: <logo@x>\r\n\
Content-Transfer-Encoding: base64\r\n\
Content-Disposition: inline; filename=\"logo.png\"\r\n\
\r\n\
{PNG_B64}\r\n\
--B--\r\n"
            )
            .into_bytes()
        }

        /// Asking again for a message whose markup shows images by `cid:`
        /// reads no blob either: the rendition is kept with its images
        /// embedded. A change of the inline references the store lists for
        /// the row makes the next request build it again.
        #[test]
        fn a_repeat_html_request_with_inline_images_reads_no_blob() {
            let fx = stored_raw(&cid_raw("inline-repeat"));
            let (first, read) = html_of(&fx.accounts, "tum", fx.row_id);
            let first = first.expect("the rendition");
            assert!(first.contains("The logo of inline-repeat."), "{first}");
            assert!(first.contains("data:image/png"), "{first}");
            assert_eq!(read, 2, "the first request reads the raw and the image");

            let (again, read) = html_of(&fx.accounts, "tum", fx.row_id);
            assert_eq!(again.expect("the rendition"), first);
            assert_eq!(read, 0, "blobs read by the repeat request");

            let store = Store::open_account("tum").expect("the store");
            store
                .conn()
                .execute(
                    "UPDATE message_blobs SET content_id = 'other@x'
                     WHERE message_row = ?1 AND kind = 'attachment'",
                    [fx.row_id],
                )
                .expect("renames the image");
            let (renamed, _) = html_of(&fx.accounts, "tum", fx.row_id);
            let renamed = renamed.expect("the rendition");
            assert!(renamed.contains("The logo of inline-repeat."), "{renamed}");
            assert!(!renamed.contains("data:image/png"), "{renamed}");
        }

        /// [`PNG_B64`] with the last byte of its final checksum changed: the
        /// same length and media type under another hash.
        const OTHER_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggw==";

        /// An image stored under a new hash with the same `Content-ID`,
        /// file name and size makes the next request embed the new bytes
        /// rather than answer the kept rendition.
        #[test]
        fn a_new_image_under_the_same_content_id_is_embedded() {
            let fx = stored_raw(&cid_raw("rehashed"));
            let (first, _) = html_of(&fx.accounts, "tum", fx.row_id);
            let first = first.expect("the rendition");
            assert!(first.contains(PNG_B64), "{first}");

            use base64::Engine as _;
            let other = base64::engine::general_purpose::STANDARD
                .decode(OTHER_PNG_B64)
                .expect("the other image");
            let blobs = BlobStore::new(crate::config::blobs_dir("tum"));
            let hash = blobs.write(&other).expect("writes the other image");
            let store = Store::open_account("tum").expect("the store");
            let changed = store
                .conn()
                .execute(
                    "UPDATE message_blobs SET hash = ?2
                     WHERE message_row = ?1 AND kind = 'attachment'",
                    rusqlite::params![fx.row_id, hash.as_str()],
                )
                .expect("points the reference at the other image");
            assert_eq!(changed, 1, "the one inline reference");

            let (again, read) = html_of(&fx.accounts, "tum", fx.row_id);
            let again = again.expect("the rendition");
            assert!(again.contains(OTHER_PNG_B64), "{again}");
            assert!(!again.contains(PNG_B64), "{again}");
            assert_eq!(read, 2, "the rebuild reads the raw and the new image");
        }

        /// A `multipart/related` message under `id` whose markup shows two
        /// images by `cid:`, `logo@x` as [`PNG_B64`] and `mark@x` as
        /// [`OTHER_PNG_B64`].
        fn two_cid_raw(id: &str) -> Vec<u8> {
            let part = |cid: &str, b64: &str| {
                format!(
                    "--B\r\n\
Content-Type: image/png; name=\"{cid}.png\"\r\n\
Content-ID: <{cid}@x>\r\n\
Content-Transfer-Encoding: base64\r\n\
Content-Disposition: inline; filename=\"{cid}.png\"\r\n\
\r\n\
{b64}\r\n"
                )
            };
            format!(
                "From: Alice <alice@example.com>\r\n\
Subject: Logos\r\n\
Message-ID: <{id}@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/related; boundary=\"B\"\r\n\
\r\n\
--B\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>The logos of {id}.</p><p><img src=\"cid:logo@x\"><img src=\"cid:mark@x\"></p>\r\n\
{}{}--B--\r\n",
                part("logo", PNG_B64),
                part("mark", OTHER_PNG_B64)
            )
            .into_bytes()
        }

        /// A rendition built while one of its inline images could not be
        /// read is not kept: once the file is back, as a repair writes it
        /// under the same hash, the next request embeds that image too.
        #[test]
        fn a_rendition_missing_an_unreadable_image_is_built_again() {
            let fx = stored_raw(&two_cid_raw("unreadable-image"));
            let store = Store::open_account("tum").expect("the store");
            let hash: String = store
                .conn()
                .query_row(
                    "SELECT hash FROM message_blobs
                     WHERE message_row = ?1 AND content_id = 'mark@x'",
                    [fx.row_id],
                    |row| row.get(0),
                )
                .expect("the second image's hash");
            let blobs = BlobStore::new(crate::config::blobs_dir("tum"));
            let file = blobs.path_for(&crate::store::blobs::BlobHash::parse(&hash).unwrap());
            let aside = file.with_extension("aside");
            std::fs::rename(&file, &aside).expect("moves the image file aside");

            let (gone, _) = html_of(&fx.accounts, "tum", fx.row_id);
            let gone = gone.expect("the rendition without the second image");
            assert!(gone.contains(PNG_B64), "{gone}");
            assert!(!gone.contains(OTHER_PNG_B64), "{gone}");

            std::fs::rename(&aside, &file).expect("puts the image file back");
            let (back, read) = html_of(&fx.accounts, "tum", fx.row_id);
            let back = back.expect("the rendition once the file is back");
            assert!(back.contains(PNG_B64), "{back}");
            assert!(back.contains(OTHER_PNG_B64), "{back}");
            assert!(read > 0, "the rendition is built again");
        }

        /// A rendition served from the cache carries the policy of the request
        /// that asked for it: asked with remote images off and then on, the
        /// second request reads no blob, and only its CSP tag differs.
        #[test]
        fn a_kept_rendition_follows_the_remote_images_setting() {
            let fx = stored_raw(&cid_raw("policy"));
            let (strict, _) = html_under(&fx.accounts, "tum", fx.row_id, false);
            let strict = strict.expect("the rendition");
            let (permissive, read) = html_under(&fx.accounts, "tum", fx.row_id, true);
            let permissive = permissive.expect("the rendition");
            assert_eq!(read, 0, "the second request is served from the cache");
            assert!(strict.contains("img-src data:;"), "{strict}");
            assert!(permissive.contains("img-src data: https:;"), "{permissive}");
            let after_policy = |html: &str| {
                assert!(html.starts_with("<meta http-equiv=\"Content-Security-Policy\""));
                html.split_once('>').expect("the policy tag").1.to_string()
            };
            assert_eq!(after_policy(&permissive), after_policy(&strict));
            assert!(strict.contains("data:image/png"), "{strict}");

            let (strict_again, read) = html_under(&fx.accounts, "tum", fx.row_id, false);
            assert_eq!(read, 0, "the third request is served from the cache");
            assert_eq!(strict_again.expect("the rendition"), strict);
        }

        /// A plain-text message asked for its HTML again is refused again,
        /// without a second read of its raw message.
        #[test]
        fn a_plain_message_refused_again_reads_no_blob() {
            let fx = stored_raw(&plain_raw("refused-again"));
            for (attempt, reads) in [("first", 1), ("repeat", 0)] {
                let (answer, read) = html_of(&fx.accounts, "tum", fx.row_id);
                let refusal = answer.expect_err("no HTML to render");
                assert_eq!(refusal.code, -32602, "{attempt}: {}", refusal.message);
                assert_eq!(read, reads, "{attempt}: blobs read");
            }
        }

        /// A row deleted and its id given to another message answers the
        /// other message's markup, not the one kept for the id.
        #[test]
        fn a_row_id_given_to_another_message_answers_its_own_markup() {
            let fx = stored_raw(&html_raw("deleted-first"));
            let (first, _) = html_of(&fx.accounts, "tum", fx.row_id);
            assert!(first.expect("the rendition").contains("deleted-first"));

            let store = Store::open_account("tum").expect("the store");
            let blobs = BlobStore::new(crate::config::blobs_dir("tum"));
            crate::store::write::delete_row(&store, &blobs, fx.row_id)
                .expect("deletes")
                .expect("the row was there");
            let reused = ingest("tum", &html_raw("deleted-second"), 8);
            assert_eq!(reused, fx.row_id, "the store gave the id again");

            let (second, read) = html_of(&fx.accounts, "tum", reused);
            let second = second.expect("the rendition");
            assert!(second.contains("The markup of deleted-second."), "{second}");
            assert!(!second.contains("deleted-first"), "{second}");
            assert_eq!(read, 1, "the new message's raw is read");
        }

        /// Another account's row under the same id answers its own markup.
        #[test]
        fn another_account_under_the_same_row_answers_its_own_markup() {
            let fx = stored_raw(&html_raw("account-tum"));
            let lmu = ingest("lmu", &html_raw("account-lmu"), 7);
            assert_eq!(lmu, fx.row_id, "both stores number from one");
            let accounts = vec![account("tum"), account("lmu")];

            let (tum, _) = html_of(&accounts, "tum", fx.row_id);
            assert!(tum.expect("the rendition").contains("account-tum"));
            let (lmu, read) = html_of(&accounts, "lmu", lmu);
            let lmu = lmu.expect("the rendition");
            assert!(lmu.contains("The markup of account-lmu."), "{lmu}");
            assert!(!lmu.contains("account-tum"), "{lmu}");
            assert_eq!(read, 1);
        }

        /// A store replaced under the same account name, as a reload that
        /// points the account at other data leaves it, answers its own
        /// markup for the same row id.
        #[test]
        fn a_replaced_store_answers_its_own_markup() {
            let before = stored_raw(&html_raw("reload-before"));
            let row = before.row_id;
            let (first, _) = html_of(&before.accounts, "tum", row);
            assert!(first.expect("the rendition").contains("reload-before"));
            drop(before);

            let after = stored_raw(&html_raw("reload-after"));
            assert_eq!(after.row_id, row);
            let (second, read) = html_of(&after.accounts, "tum", row);
            let second = second.expect("the rendition");
            assert!(second.contains("The markup of reload-after."), "{second}");
            assert!(!second.contains("reload-before"), "{second}");
            assert_eq!(read, 1);
        }

        /// A moved row keeps its id and its blobs, so its markup, which a
        /// repeat request answers from the cache, is still its own.
        #[test]
        fn a_moved_row_answers_its_own_markup() {
            let fx = stored_raw(&html_raw("moved"));
            let (first, _) = html_of(&fx.accounts, "tum", fx.row_id);
            let first = first.expect("the rendition");

            let store = Store::open_account("tum").expect("the store");
            crate::store::write::move_row(&store, fx.row_id, "Archive")
                .expect("moves")
                .expect("the row was there");
            let (moved, _) = html_of(&fx.accounts, "tum", fx.row_id);
            assert_eq!(moved.expect("the rendition"), first);
        }

        /// A raw message that could not be read is not kept as "no
        /// markup": once its file is back, as a repair writes it under the
        /// same hash, the next request answers the markup.
        #[test]
        fn a_raw_message_that_failed_to_read_is_read_again() {
            let fx = stored_raw(&html_raw("unreadable"));
            let store = Store::open_account("tum").expect("the store");
            let hash = crate::store::read::blob_hash_of_kind(&store, fx.row_id, "raw")
                .expect("the raw hash");
            let blobs = BlobStore::new(crate::config::blobs_dir("tum"));
            let file = blobs.path_for(&crate::store::blobs::BlobHash::parse(&hash).unwrap());
            let aside = file.with_extension("aside");
            std::fs::rename(&file, &aside).expect("moves the raw file aside");

            let (gone, _) = html_of(&fx.accounts, "tum", fx.row_id);
            assert!(gone.is_err(), "no raw message, no markup: {gone:?}");

            std::fs::rename(&aside, &file).expect("puts the raw file back");
            let (back, read) = html_of(&fx.accounts, "tum", fx.row_id);
            let back = back.expect("the rendition once the file is back");
            assert!(back.contains("The markup of unreadable."), "{back}");
            assert_eq!(read, 1, "the raw message is read again");
        }
    }
}
