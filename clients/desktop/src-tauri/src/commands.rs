//! The Tauri commands: narrow, typed, and the only way the frontend reaches
//! the daemon. The frontend never sends a method string; each command names
//! the one method it calls, with its own budget.
//!
//! Every argument and every field is snake_case on the wire (the commands use
//! `rename_all = "snake_case"`), matching the protocol types the results
//! embed. Every command answers `Result<T, GuiError>`.
//!
//! The bodies are plain functions over a [`Door`] (the `*_on` functions), so
//! the tests run them over the fixture; the `#[tauri::command]` wrappers only
//! fetch the door and move the blocking call off the async runtime.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use mp_client::queries;
use mp_core::draft::DraftRecipientEdit;
use mp_core::selector::DRAFTS_MAILBOX;
use mp_protocol::draft::{
    DraftCreated, DraftKind, DraftListing, DraftLocation, DraftMessage, DraftPreview,
    DraftResolved, DraftValidation,
};
use mp_protocol::events::DraftInvalid;
use mp_protocol::listing::{ConversationRow, MessageListRow, SearchOrder, ThreadListing};
use mp_protocol::send::{HoldListing, OutboxListing};
use mp_protocol::state::{AccountState, Bootstrap, FolderPolicy, OutboxCounts, SyncHealthState};
use mp_protocol::{PROTOCOL_MAX, PROTOCOL_MIN};

use crate::connector;
use crate::error::{Addressing, GuiError};
use crate::navigation::InterceptLog;
use crate::reader;
use crate::session::{
    Budgeted, ConnectionStatus, Door, GuiEvent, InterceptSource, InterceptedUrl, PendingKind,
    SessionHandle, CONNECT_WAIT,
};

const LIST_BUDGET: Duration = Duration::from_secs(15);
const MESSAGE_BUDGET: Duration = Duration::from_secs(10);
const SEARCH_BUDGET: Duration = Duration::from_secs(20);
const START_BUDGET: Duration = Duration::from_secs(10);
const CANCEL_BUDGET: Duration = Duration::from_secs(5);
/// One message of a mutation batch: a local commit, no server round trip.
const MUTATION_BUDGET: Duration = Duration::from_secs(10);
const HOLD_BUDGET: Duration = Duration::from_secs(5);
/// A draft written from a stored message reads the store and, for a forward,
/// materialises the original attachments.
const DRAFT_BUDGET: Duration = Duration::from_secs(20);
/// A draft query, or one status line rewritten.
const DRAFT_QUERY_BUDGET: Duration = Duration::from_secs(10);
/// A fetch of one server-only message: a login, a SELECT and one FETCH.
const FETCH_BUDGET: Duration = Duration::from_secs(90);

/// `MP_DESKTOP_STUB_OPENER=1`: `open_external` records instead of opening.
pub const STUB_OPENER_ENV: &str = "MP_DESKTOP_STUB_OPENER";

pub(crate) fn call(
    door: &Door,
    method: &str,
    params: Value,
    budget: Duration,
    how: Addressing,
) -> Result<Value, GuiError> {
    door.call_within(method, params, budget)
        .map_err(|e| GuiError::from_call(&e, how))
}

/// Run a blocking body off the async runtime.
pub(crate) async fn blocking<T, F>(f: F) -> Result<T, GuiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, GuiError> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| GuiError::internal(format!("the command task failed: {e}")))?
}

/// Fetch the door, then run `f` with it off the async runtime.
pub(crate) async fn with_door<T, F>(session: &SessionHandle, f: F) -> Result<T, GuiError>
where
    T: Send + 'static,
    F: FnOnce(&SessionHandle, &Door) -> Result<T, GuiError> + Send + 'static,
{
    let session = session.clone();
    blocking(move || {
        let door = session.door(CONNECT_WAIT)?;
        f(&session, &door)
    })
    .await
}

// ---------------------------------------------------------------------------
// Result shapes
// ---------------------------------------------------------------------------

/// One configured account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct AccountInfo {
    pub name: String,
    /// The first configured account.
    pub default: bool,
    /// `imap` or `graph`.
    pub backend: String,
    /// `account.list`'s store state: `ready` or `blocked`.
    pub store_state: String,
    /// Whether the account's one server is its calendar's (PERSO-318), whose
    /// sync a cancel does not cut short (`account.list`'s `calendar_only`,
    /// false from a daemon that sends none).
    pub calendar_only: bool,
    /// The runtime state at the last bootstrap (live changes arrive as
    /// `account.state_changed` events).
    pub runtime_state: AccountState,
    /// The last completed sync at the last bootstrap (live changes arrive as
    /// `sync.completed` events).
    pub sync_health: SyncHealthState,
    pub outbox: OutboxCounts,
}

/// What a sidebar row is, from its role (the TUI's `MailboxKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum MailboxKind {
    Inbox,
    Drafts,
    Sent,
    Archive,
    /// The server's trash folder, found by its role (#0141).
    Trash,
    /// The server's junk folder, found by its role (#0141).
    Junk,
    Extra,
}

impl MailboxKind {
    fn from_role(role: &str) -> MailboxKind {
        match role {
            "inbox" => MailboxKind::Inbox,
            "drafts" => MailboxKind::Drafts,
            "sent" => MailboxKind::Sent,
            "archive" => MailboxKind::Archive,
            "trash" => MailboxKind::Trash,
            "junk" => MailboxKind::Junk,
            _ => MailboxKind::Extra,
        }
    }
}

/// One sidebar mailbox: the TUI's `MailboxInfo` projection plus its counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MailboxInfo {
    /// The store key `list_messages` takes.
    pub slug: String,
    pub label: String,
    pub role: String,
    pub kind: MailboxKind,
    /// The folder's server name, `None` for the local Drafts view (#0141).
    pub server: Option<String>,
    /// How the daemon keeps the folder: `status-only` counts are the
    /// server's and the store holds at most a tail of the folder (#0141).
    pub policy: FolderPolicy,
    pub total: u64,
    pub unread: u64,
    pub badge: u64,
}

/// One account's sidebar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MailboxListing {
    pub account: String,
    pub mailboxes: Vec<MailboxInfo>,
    /// Sums over the `sync` mailboxes, Drafts excluded from `unread` (it has
    /// none): the trash, the junk and Proton's labels are counted by the
    /// server and are not mail the account received (#0141).
    pub total: u64,
    pub unread: u64,
    pub runtime_state: AccountState,
    pub sync_health: SyncHealthState,
}

/// A mailbox's contents: messages, or the Drafts listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageList {
    Messages {
        account: String,
        /// The resolved mailbox slug.
        mailbox: String,
        total: u64,
        rows: Vec<MessageListRow>,
    },
    Drafts {
        account: String,
        listing: DraftListing,
    },
    // One row per conversation (#0142), from `message.list_conversations`:
    // `total` is the conversation count, and Drafts never lists this way.
    Conversations {
        account: String,
        /// The resolved mailbox slug.
        mailbox: String,
        total: u64,
        rows: Vec<ConversationRow>,
    },
}

/// The text the reader shows for one message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MessageText {
    pub account: String,
    pub row_id: i64,
    /// The text the reader shows: the body, or the daemon's sentence for one
    /// it is still fetching or could not get back; `None` when the message
    /// has no text body.
    pub body: Option<String>,
    /// Whether `body` is that sentence rather than the message's own text
    /// (PERSO-205): the reader shows it and keeps no copy, and the daemon's
    /// `message.body_fetched` for the row makes it read again.
    pub transient: bool,
    /// Whether `body` is the head of a longer text, cut at the read's
    /// `body_limit`: the reader offers to load the rest.
    pub truncated: bool,
}

/// One attachment of a message.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct Attachment {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size: u64,
    /// An image the body shows by `cid:` URL (PERSO-165): listed after the
    /// real attachments with an `inline` tag, and still openable and saveable.
    #[serde(default)]
    pub inline: bool,
}

/// The headers of one message (the `message.get` record without its body)
/// and the reader URL its HTML is served at.
///
/// A header the message did not carry is `null` on the wire
/// (`read_cmd::ShownMessage`), which `#[serde(default)]` alone does not
/// accept, so every header is an `Option`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MessageMeta {
    #[serde(default)]
    pub row_id: i64,
    /// `mpmsg://localhost/<account>/<row_id>`, for the reader iframe.
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub selector: String,
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub mailbox: String,
    #[serde(default)]
    pub message_id: String,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub cc: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    /// The `Date:` header as stored.
    #[serde(default)]
    pub date: Option<String>,
    /// `read`, `answered`, `flagged`, ... as `mp mail show --json` prints them.
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default)]
    pub invite: bool,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

/// `message.search`'s params, mirroring `mp mail search --local`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct LocalSearchParams {
    pub account: String,
    #[serde(default)]
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The order of the hits (PERSO-273); the daemon's newest first when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<SearchOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// The `--body` filter (`body` on the wire is the "send bodies" switch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_attachment: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// One local hit: a listing row plus the mailbox it was found in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct LocalSearchHit {
    pub mailbox: String,
    #[serde(flatten)]
    pub row: MessageListRow,
}

/// A local search's answer: the hits, in the order the daemon echoes
/// (PERSO-273), which is what the results name rather than the order asked
/// for; a daemon from before PERSO-273 echoes none and ranks, so its answer
/// is `relevance`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct LocalSearchAnswer {
    pub order: SearchOrder,
    pub hits: Vec<LocalSearchHit>,
}

/// `message.search_server`'s params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct ServerSearchParams {
    pub account: String,
    pub query: String,
    /// Sidebar labels or server names; when absent, every folder the
    /// account syncs (#0141), or on Graph every folder, each hit labelled
    /// with its mailbox or its folder's display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailboxes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The order of the hits (PERSO-273); the daemon's newest first when
    /// absent, and a server, which gives no score, answers `relevance`
    /// newest first. The settle echoes it beside `hit_order`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<SearchOrder>,
    /// The Message-IDs the local pass already shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_message_ids: Option<Vec<String>>,
}

/// The Server Search form, the TUI overlay's fields (#0086b, PERSO-115):
/// four text fields, two `YYYY-MM-DD` dates, the attachment toggle, and the
/// raw-grammar Advanced line, which takes over when it holds anything. The
/// scope toggle is the frontend's, since it names mailboxes and not terms.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct SearchForm {
    pub from: String,
    pub to: String,
    pub subject: String,
    /// Free text in the grammar, so `a OR b` and quoted phrases work.
    pub keywords: String,
    pub after: String,
    pub before: String,
    pub attachment: bool,
    pub advanced: String,
}

/// What [`search_plan`] made of a [`SearchForm`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SearchPlan {
    /// Nothing entered anywhere: Enter does not search, as in the TUI.
    Blank,
    /// The parser's or a date's refusal, verbatim (a parse error is three
    /// lines, the last a caret under the offending character).
    Invalid { message: String },
    Query {
        /// The query rendered back into the grammar both search methods read.
        query: String,
        /// Whether the store's index can answer it: `to:`, `cc:`,
        /// `message-id:`, a date inside an OR group and an OR group mixing
        /// `filename:` with another term are the server's alone, and
        /// `message.search` refuses them.
        local: bool,
        /// The query's own `in:` mailbox, which overrides the form's scope.
        in_mailbox: Option<String>,
    },
}

/// Build the query a [`SearchForm`] describes with
/// `mp_core::search::SearchFields::build_query`, the lowering the TUI's
/// `SearchForm::build_query` calls too, so the two clients cannot drift: a
/// non-blank Advanced line is parsed on its own, else `keywords` is the
/// positional grammar and the other fields are `mp mail search`'s flags. The list
/// header's typed query goes through it as `keywords`.
pub fn search_plan(form: &SearchForm) -> SearchPlan {
    use mp_core::search;
    let fields = search::SearchFields {
        from: form.from.clone(),
        to: form.to.clone(),
        subject: form.subject.clone(),
        keywords: form.keywords.clone(),
        after: form.after.clone(),
        before: form.before.clone(),
        attachment: form.attachment,
        advanced: form.advanced.clone(),
    };
    match fields.build_query() {
        Ok(None) => SearchPlan::Blank,
        Err(message) => SearchPlan::Invalid { message },
        Ok(Some(query)) => SearchPlan::Query {
            query: search::to_query_string(&query),
            local: search::to_fts(&query).is_ok(),
            in_mailbox: query.in_mailbox.clone(),
        },
    }
}

/// A started server search. Hits arrive as `message.server_hit` events and
/// the end as `operation.finished`, both carrying this id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct OperationStarted {
    pub operation_id: String,
}

/// What `message.fetch` settled with: the row the message is in now, and
/// whether the store already held it (then nothing was fetched).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct FetchOutcome {
    pub account: String,
    /// The store's mailbox key.
    pub mailbox: String,
    pub uid: i64,
    pub row_id: i64,
    pub selector: String,
    pub already_present: bool,
}

/// What a cancel came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum CancelOutcome {
    Cancelled,
    /// It had already finished; nothing to cancel.
    AlreadySettled,
}

/// Where a move or an archive put the message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MovedTo {
    pub mailbox: String,
    pub selector: String,
}

/// The daemon's answer to one message mutation (`message.archive`,
/// `message.delete`, `message.move`, `message.set_flag`, `message.set_read`),
/// which the daemon builds inline, plus the `row_id` the GUI named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MutationAck {
    /// The row the call named; not on the wire.
    #[serde(default)]
    pub row_id: i64,
    pub account: String,
    /// `<mailbox>/<uid>` before the mutation.
    pub id: String,
    /// The selector before the mutation.
    pub selector: String,
    /// The mailbox the message was in.
    pub mailbox: String,
    /// Archive and move only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<MovedTo>,
    /// `message.set_read` only: the state set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<bool>,
    /// `message.set_flag` only: the state set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flagged: Option<bool>,
}

/// One message of a batch the daemon refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MutationFailure {
    pub row_id: i64,
    pub error: GuiError,
}

/// What a mutation over a list of rows came to, one call per row in the
/// list's order, as the TUI does it. A row the daemon refused (gone, or
/// never there) is in `failed` and the rest go ahead.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct MutationBatch {
    pub done: Vec<MutationAck>,
    pub failed: Vec<MutationFailure>,
}

/// The daemon's answer to one `draft.discard`, which it builds inline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftDiscarded {
    pub account: String,
    pub id: String,
    pub selector: String,
    /// The status the draft was in (`draft`, `approved`, ...).
    pub status: String,
}

/// One draft of a batch the daemon refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftDiscardFailure {
    pub id: String,
    pub error: GuiError,
}

/// What a `draft.discard` over a list of ids came to, one call per id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftDiscardBatch {
    pub done: Vec<DraftDiscarded>,
    pub failed: Vec<DraftDiscardFailure>,
}

/// The compose wizard's recipients and subject, which replace what the
/// builder derived. An empty string clears the field.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftHeaders {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
}

/// A recipient field as the TUI's wizard submits it: trimmed, and without the
/// trailing separators an autocompleted address leaves.
fn recipient_field(value: &str) -> String {
    value
        .trim()
        .trim_end_matches(|c: char| c == ',' || c.is_whitespace())
        .to_string()
}

impl DraftHeaders {
    fn edit(&self) -> DraftRecipientEdit {
        DraftRecipientEdit {
            to: recipient_field(&self.to),
            cc: recipient_field(&self.cc),
            bcc: recipient_field(&self.bcc),
            subject: self.subject.trim().to_string(),
        }
    }

    fn wire(&self) -> Value {
        let edit = self.edit();
        json!({"to": edit.to, "cc": edit.cc, "bcc": edit.bcc, "subject": edit.subject})
    }
}

/// The daemon's answer to one `draft.approve` or `draft.demote`, which it
/// builds inline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftStatusChanged {
    pub account: String,
    pub id: String,
    /// The status now: `approved` or `draft`.
    pub status: String,
    pub path: String,
}

/// One draft of an approve or demote batch the daemon refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftStatusFailure {
    pub id: String,
    pub error: GuiError,
    /// For a file that does not parse (`-32010` `draft_invalid`): the file
    /// and why, as `draft.invalid` carries them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalid: Option<DraftInvalid>,
}

/// What `draft.approve` or `draft.demote` over a list of ids came to, one call
/// per id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftStatusBatch {
    pub done: Vec<DraftStatusChanged>,
    pub failed: Vec<DraftStatusFailure>,
}

/// The signatures a draft can carry, and the account's default: the shape of
/// `mp_protocol::signature::SignatureListing`, kept under this name for the
/// frontend's generated types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct SignatureListing {
    pub account: String,
    /// The signature names, sorted.
    pub names: Vec<String>,
    /// The account's default, `null` when it has none.
    pub default: Option<String>,
}

/// The daemon's answer to `send.cancel_hold`, which it builds inline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct HoldCancelled {
    pub cancelled: bool,
    pub operation_id: String,
    /// The revision the cancel moved the daemon to.
    pub revision: u64,
}

/// A send `send_draft` or `send_approved` started. It ends with the
/// operation's `operation.finished`, `operation_settled` or
/// `operation_dropped` (kind `send` or `send_approved`), whose `result` is
/// a `SendOutcome` or an `ApprovedOutcome`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct SendStarted {
    pub operation_id: String,
    /// Whether the daemon armed its undo hold; `false` when the call asked
    /// for none or `email.send_hold_secs` is 0, and then no `send.hold_*`
    /// event follows.
    pub held: bool,
    /// `send_draft` approved the draft first, which a cancelled or failed
    /// send leaves approved.
    pub approved: bool,
}

/// The daemon's answer to `send.outbox_discard`, which it builds inline:
/// the row and the message it carried, so the client can name what it
/// dropped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct OutboxDiscarded {
    pub discarded: bool,
    pub row_id: i64,
    pub message_id: String,
    /// The revision the discard moved the daemon to.
    pub revision: u64,
}

/// Why `send_draft` did not start a send: a `GuiError`, and for a draft
/// whose file does not parse (`-32010` `draft_invalid`), the file and why,
/// as `draft.invalid` carries them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct SendRefusal {
    #[serde(flatten)]
    #[cfg_attr(test, ts(flatten))]
    pub error: GuiError,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub invalid: Option<Box<DraftInvalid>>,
}

impl From<GuiError> for SendRefusal {
    fn from(error: GuiError) -> SendRefusal {
        SendRefusal {
            error,
            invalid: None,
        }
    }
}

/// Which sync pass `sync_trigger` starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    /// `sync.quick`: the newest messages of each mailbox.
    Quick,
    /// `sync.full`: every message.
    Full,
}

impl SyncMode {
    fn method(self) -> &'static str {
        match self {
            SyncMode::Quick => "sync.quick",
            SyncMode::Full => "sync.full",
        }
    }
}

/// Versions on both sides of the socket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct VersionInfo {
    pub app_version: String,
    pub protocol_min: u32,
    pub protocol_max: u32,
    pub daemon: Option<connector::Hello>,
    pub fixture: bool,
    // The profile the app was launched on, `None` for the default (PERSO-176).
    pub profile: Option<String>,
}

// ---------------------------------------------------------------------------
// Bodies over a door
// ---------------------------------------------------------------------------

pub fn list_accounts_on(
    door: &Door,
    snapshot: Option<&Bootstrap>,
) -> Result<Vec<AccountInfo>, GuiError> {
    let answer = call(
        door,
        "account.list",
        json!({}),
        LIST_BUDGET,
        Addressing::Params,
    )?;
    let rows = answer["accounts"].as_array().cloned().unwrap_or_default();
    Ok(rows
        .iter()
        .map(|row| {
            let name = row["name"].as_str().unwrap_or_default().to_string();
            let snap = snapshot.and_then(|b| b.snapshot.accounts.iter().find(|a| a.name == name));
            AccountInfo {
                default: row["default"].as_bool().unwrap_or(false),
                backend: row["backend"].as_str().unwrap_or_default().to_string(),
                store_state: row["state"].as_str().unwrap_or_default().to_string(),
                calendar_only: row["calendar_only"].as_bool().unwrap_or(false),
                runtime_state: snap.map(|a| a.state).unwrap_or_default(),
                sync_health: snap.map(|a| a.sync_health.state).unwrap_or_default(),
                outbox: snapshot
                    .map(|b| b.snapshot.outbox_of(&name))
                    .unwrap_or_default(),
                name,
            }
        })
        .collect())
}

pub fn list_mailboxes_on(
    door: &Door,
    snapshot: Option<&Bootstrap>,
    account: &str,
) -> Result<MailboxListing, GuiError> {
    let q = Budgeted {
        door,
        budget: LIST_BUDGET,
    };
    let rows = queries::mailbox_rows(&q, account)
        .map_err(|e| GuiError::from_call(&e, Addressing::Resource))?;
    let mailboxes: Vec<MailboxInfo> = rows
        .into_iter()
        .map(|row| MailboxInfo {
            kind: MailboxKind::from_role(&row.role),
            slug: row.slug,
            label: row.label,
            role: row.role,
            server: row.server,
            policy: row.policy,
            total: row.total,
            unread: row.unread,
            badge: row.badge,
        })
        .collect();
    let snap = snapshot.and_then(|b| b.snapshot.accounts.iter().find(|a| a.name == account));
    let (total, unread) = received_totals(&mailboxes);
    Ok(MailboxListing {
        account: account.to_string(),
        total,
        unread,
        runtime_state: snap.map(|a| a.state).unwrap_or_default(),
        sync_health: snap.map(|a| a.sync_health.state).unwrap_or_default(),
        mailboxes,
    })
}

/// An account's total and unread counts: the sums over its `sync` mailboxes,
/// which hold the mail it received. A `status-only` folder's counts are the
/// server's, for the trash, the junk and Proton's labels, whose messages a
/// badge must not count again (#0141).
fn received_totals(mailboxes: &[MailboxInfo]) -> (u64, u64) {
    mailboxes
        .iter()
        .filter(|m| m.policy == FolderPolicy::Sync)
        .fold((0, 0), |(total, unread), m| {
            (total + m.total, unread + m.unread)
        })
}

pub fn list_messages_on(
    door: &Door,
    account: &str,
    mailbox: &str,
) -> Result<MessageList, GuiError> {
    let q = Budgeted {
        door,
        budget: LIST_BUDGET,
    };
    if mailbox.eq_ignore_ascii_case(DRAFTS_MAILBOX) {
        let listing = queries::list_drafts(&q, account)
            .map_err(|e| GuiError::from_call(&e, Addressing::Resource))?;
        return Ok(MessageList::Drafts {
            account: account.to_string(),
            listing,
        });
    }
    // `message.list_stream` against a daemon (#0138): the rows arrive in
    // chunks of about 1 MiB and are collected on the session thread, so a
    // mailbox past the 16 MiB response cap still lists, and the frontend
    // still receives one whole list.
    let listing = queries::Queries::list_stream(&q, account, mailbox)
        .map_err(|e| GuiError::from_call(&e, Addressing::Resource))?;
    Ok(MessageList::Messages {
        account: account.to_string(),
        mailbox: listing.mailbox,
        total: listing.total,
        rows: listing.messages,
    })
}

/// [`list_messages_on`] in conversation mode (#0142): one row per
/// conversation through `Budgeted`'s `list_conversations`, the streamed
/// `message.list_conversations` against a daemon. Drafts stays the flat
/// `draft.list`, which no conversation groups.
pub fn list_conversations_on(
    door: &Door,
    account: &str,
    mailbox: &str,
) -> Result<MessageList, GuiError> {
    if mailbox.eq_ignore_ascii_case(DRAFTS_MAILBOX) {
        return list_messages_on(door, account, mailbox);
    }
    let q = Budgeted {
        door,
        budget: LIST_BUDGET,
    };
    let listing = queries::Queries::list_conversations(&q, account, mailbox)
        .map_err(|e| GuiError::from_call(&e, Addressing::Resource))?;
    Ok(MessageList::Conversations {
        account: account.to_string(),
        mailbox: listing.mailbox,
        total: listing.total,
        rows: listing.conversations,
    })
}

/// The members of one listed conversation, the expansion under its row
/// (#0142): `message.thread` of the row with `prefer_mailbox` set to the
/// listed mailbox and the drafts that answer it, oldest first.
pub fn message_thread_on(
    door: &Door,
    account: &str,
    row_id: i64,
    mailbox: &str,
) -> Result<ThreadListing, GuiError> {
    let q = Budgeted {
        door,
        budget: MESSAGE_BUDGET,
    };
    queries::Queries::thread_expanded(&q, account, row_id, mailbox)
        .map_err(|e| GuiError::from_call(&e, Addressing::Resource))
}

/// The reader's text of one row, its head of `body_limit` bytes when one is
/// given (D4): the text mode reads that head and the rest on request.
pub fn message_text_on(
    door: &Door,
    account: &str,
    row_id: i64,
    body_limit: Option<usize>,
) -> Result<MessageText, GuiError> {
    let q = Budgeted {
        door,
        budget: MESSAGE_BUDGET,
    };
    let preview = queries::message_preview_within(&q, account, row_id, body_limit)
        .map_err(|e| GuiError::from_call(&e, Addressing::Resource))?;
    Ok(MessageText {
        account: account.to_string(),
        row_id,
        body: preview.reading_text(),
        transient: preview.is_transient(),
        truncated: preview.truncated,
    })
}

pub fn message_html_meta_on(
    door: &Door,
    account: &str,
    row_id: i64,
) -> Result<MessageMeta, GuiError> {
    let answer = call(
        door,
        "message.get",
        json!({"account": account, "row_id": row_id, "body": false}),
        MESSAGE_BUDGET,
        Addressing::Resource,
    )?;
    let mut meta: MessageMeta = serde_json::from_value(answer)
        .map_err(|e| GuiError::protocol(format!("message.get did not decode: {e}")))?;
    meta.row_id = row_id;
    meta.html_url = reader::message_url(account, row_id);
    Ok(meta)
}

pub fn search_local_on(
    door: &Door,
    params: &LocalSearchParams,
) -> Result<LocalSearchAnswer, GuiError> {
    let mut wire = serde_json::to_value(params).map_err(GuiError::internal)?;
    wire["body"] = json!(false);
    let answer = call(
        door,
        "message.search",
        wire,
        SEARCH_BUDGET,
        Addressing::Params,
    )?;
    Ok(LocalSearchAnswer {
        order: queries::decode_search_order(&answer),
        hits: queries::decode_search_hits(&answer)
            .into_iter()
            .map(|hit| LocalSearchHit {
                mailbox: hit.mailbox,
                row: hit.row,
            })
            .collect(),
    })
}

pub fn search_server_start_on(
    session: &SessionHandle,
    door: &Door,
    params: &ServerSearchParams,
) -> Result<OperationStarted, GuiError> {
    let wire = serde_json::to_value(params).map_err(GuiError::internal)?;
    let operation_id = session.start_operation(
        door,
        "message.search_server",
        wire,
        PendingKind::ServerSearch,
        START_BUDGET,
    )?;
    Ok(OperationStarted { operation_id })
}

/// Cancel any operation by id: `operation.cancel`.
///
/// The operation stays awaited, so its `cancelled` finish reaches the
/// frontend and ends it the way every other end does. One that already
/// ended, or that the daemon has forgotten, answers `already_settled`: either
/// way it is not running, and its own end has come or will come.
///
/// The daemon settles the operation at once, but a worker that never looks
/// at its token runs on: a contact rebuild may still write its index, and an
/// RSVP or an invitation already handed to the transport may still go out.
pub fn operation_cancel_on(door: &Door, operation_id: &str) -> Result<CancelOutcome, GuiError> {
    match call(
        door,
        "operation.cancel",
        json!({"operation_id": operation_id}),
        CANCEL_BUDGET,
        Addressing::Resource,
    ) {
        Ok(_) => Ok(CancelOutcome::Cancelled),
        Err(GuiError::NotFound { .. }) => Ok(CancelOutcome::AlreadySettled),
        Err(e) => Err(e),
    }
}

/// Cancel a server search and stop awaiting it: the frontend ends the search
/// itself on the answer, so no finish follows.
pub fn search_server_cancel_on(
    session: &SessionHandle,
    door: &Door,
    operation_id: &str,
) -> Result<CancelOutcome, GuiError> {
    let result = operation_cancel_on(door, operation_id);
    session.forget_operation(operation_id);
    result
}

/// Fetch the server-only message `message_id` of `mailbox` (a sidebar label
/// or a server name) into the store, the TUI search overlay's `f` (LST-09).
///
/// `message.fetch` is an operation; one message is quick, so this blocks on
/// its `operation.finished` through [`SessionHandle::await_operation`] rather
/// than making the frontend await an id. A message the store already holds
/// answers at once with `already_present`. The row it lands in reaches the
/// lists through the counts invalidation the daemon publishes.
pub fn message_fetch_on(
    session: &SessionHandle,
    door: &Door,
    account: &str,
    mailbox: &str,
    message_id: &str,
) -> Result<FetchOutcome, GuiError> {
    let end = session.await_operation(
        door,
        "message.fetch",
        json!({"account": account, "mailbox": mailbox, "message_id": message_id}),
        START_BUDGET,
        FETCH_BUDGET,
    )?;
    match end["state"].as_str() {
        Some("succeeded") => decode("message.fetch", end["result"].clone()),
        Some("cancelled") => Err(GuiError::protocol("The fetch was cancelled")),
        _ => {
            let why = end["error"]["message"]
                .as_str()
                .unwrap_or("no reason given");
            Err(GuiError::protocol(format!("The fetch failed: {why}")))
        }
    }
}

/// A refusal that is about one row of a batch (it is gone, or a parameter
/// the row made wrong), after which the next row still goes. Anything else
/// (no daemon, an unknown account, a timeout) is about the whole batch.
fn about_one_row(error: &GuiError) -> bool {
    // Every per-row refusal of the daemon's `message.*` mutations and of
    // `draft.discard` is `-32602` (no such row, a destination it cannot move
    // to, an approved draft), which a resource call reads as `NotFound`. An
    // account that is not ready (`-32006`) or a store failure (`-32603`) is
    // about the whole batch.
    matches!(
        error,
        GuiError::NotFound {
            code: Some(-32602),
            ..
        }
    )
}

/// What a batch came to: the answers, and the items refused with why.
type Outcomes<I, T> = (Vec<T>, Vec<(I, GuiError)>);

/// Run `each` over `items` in order, one call per item.
///
/// A per-row refusal lands in `failed` and the batch goes on. An error about
/// the whole batch stops it: it is the command's error when nothing was done
/// yet, and otherwise the error of every item not done, so the answer still
/// says which rows changed.
fn each_of<I: Clone, T>(
    items: &[I],
    each: impl FnMut(&I) -> Result<T, GuiError>,
) -> Result<Outcomes<I, T>, GuiError> {
    each_of_by(items, about_one_row, each)
}

/// [`each_of`], with `per_row` deciding which refusals are about one row.
fn each_of_by<I: Clone, T>(
    items: &[I],
    per_row: fn(&GuiError) -> bool,
    mut each: impl FnMut(&I) -> Result<T, GuiError>,
) -> Result<Outcomes<I, T>, GuiError> {
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for (i, item) in items.iter().enumerate() {
        match each(item) {
            Ok(answer) => done.push(answer),
            Err(e) if per_row(&e) => failed.push((item.clone(), e)),
            Err(e) if done.is_empty() => return Err(e),
            Err(e) => {
                failed.extend(items[i..].iter().map(|rest| (rest.clone(), e.clone())));
                break;
            }
        }
    }
    Ok((done, failed))
}

/// One message mutation over `row_ids`, always `settle: false`: the daemon
/// commits each row and its owed server op and drains them once the
/// account's mutations have been quiet for 1.5 s (#0133).
fn mutate_on(
    door: &Door,
    method: &str,
    account: &str,
    row_ids: &[i64],
    extra: &[(&str, Value)],
) -> Result<MutationBatch, GuiError> {
    let (done, failed) = each_of(row_ids, |&row_id| {
        let mut params = json!({"account": account, "row_id": row_id, "settle": false});
        for (key, value) in extra {
            params[*key] = value.clone();
        }
        let answer = call(door, method, params, MUTATION_BUDGET, Addressing::Resource)?;
        let mut ack: MutationAck = serde_json::from_value(answer)
            .map_err(|e| GuiError::protocol(format!("{method} did not decode: {e}")))?;
        ack.row_id = row_id;
        Ok(ack)
    })?;
    Ok(MutationBatch {
        done,
        failed: failed
            .into_iter()
            .map(|(row_id, error)| MutationFailure { row_id, error })
            .collect(),
    })
}

pub fn message_archive_on(
    door: &Door,
    account: &str,
    row_ids: &[i64],
) -> Result<MutationBatch, GuiError> {
    mutate_on(door, "message.archive", account, row_ids, &[])
}

pub fn message_delete_on(
    door: &Door,
    account: &str,
    row_ids: &[i64],
) -> Result<MutationBatch, GuiError> {
    mutate_on(door, "message.delete", account, row_ids, &[])
}

pub fn message_move_on(
    door: &Door,
    account: &str,
    row_ids: &[i64],
    destination: &str,
) -> Result<MutationBatch, GuiError> {
    mutate_on(
        door,
        "message.move",
        account,
        row_ids,
        &[("destination", json!(destination))],
    )
}

pub fn message_set_flag_on(
    door: &Door,
    account: &str,
    row_ids: &[i64],
    flagged: bool,
) -> Result<MutationBatch, GuiError> {
    mutate_on(
        door,
        "message.set_flag",
        account,
        row_ids,
        &[("flagged", json!(flagged))],
    )
}

pub fn message_set_read_on(
    door: &Door,
    account: &str,
    row_ids: &[i64],
    read: bool,
) -> Result<MutationBatch, GuiError> {
    mutate_on(
        door,
        "message.set_read",
        account,
        row_ids,
        &[("read", json!(read))],
    )
}

/// `draft.discard` over `ids`, never forced: an approved draft is refused,
/// the way the TUI refuses it.
pub fn draft_discard_on(
    door: &Door,
    account: &str,
    ids: &[String],
) -> Result<DraftDiscardBatch, GuiError> {
    let (done, failed) = each_of(ids, |id| {
        let answer = call(
            door,
            "draft.discard",
            json!({"account": account, "id": id}),
            MUTATION_BUDGET,
            Addressing::Resource,
        )?;
        serde_json::from_value::<DraftDiscarded>(answer)
            .map_err(|e| GuiError::protocol(format!("draft.discard did not decode: {e}")))
    })?;
    Ok(DraftDiscardBatch {
        done,
        failed: failed
            .into_iter()
            .map(|(id, error)| DraftDiscardFailure { id, error })
            .collect(),
    })
}

/// Decode a daemon answer into `T`.
pub(crate) fn decode<T: serde::de::DeserializeOwned>(
    method: &str,
    answer: Value,
) -> Result<T, GuiError> {
    serde_json::from_value(answer)
        .map_err(|e| GuiError::protocol(format!("{method} did not decode: {e}")))
}

/// `draft.create`: a draft named `name` in the account's drafts directory,
/// written whole by the daemon with the wizard's `headers` and its inline
/// `body` above the signature. A name already taken is the daemon's
/// `-32602`, a `protocol` error whose message names the path.
pub fn draft_create_on(
    door: &Door,
    account: &str,
    name: &str,
    signature: Option<&str>,
    no_signature: bool,
    headers: Option<&DraftHeaders>,
    body: Option<&str>,
) -> Result<DraftCreated, GuiError> {
    let mut params = json!({"account": account, "name": name});
    with_signature(&mut params, signature, no_signature);
    if let Some(headers) = headers {
        params["headers"] = headers.wire();
    }
    if let Some(body) = body.filter(|b| !b.trim().is_empty()) {
        params["body"] = json!(body);
    }
    let answer = call(
        door,
        "draft.create",
        params,
        DRAFT_QUERY_BUDGET,
        Addressing::Params,
    )?;
    decode("draft.create", answer)
}

/// The signature a written draft carries: the one named, none with
/// `no_signature`, and the account's default when neither is given, which the
/// daemon resolves.
fn with_signature(params: &mut Value, signature: Option<&str>, no_signature: bool) {
    if let Some(signature) = signature {
        params["signature"] = json!(signature);
    }
    if no_signature {
        params["no_signature"] = json!(true);
    }
}

/// `draft.reply` or `draft.forward` over `params`, the account, the source and
/// the method's own field, waiting `budget`.
fn draft_from_row_on(
    door: &Door,
    method: &str,
    mut params: Value,
    headers: Option<&DraftHeaders>,
    signature: Option<&str>,
    no_signature: bool,
    budget: Duration,
) -> Result<DraftCreated, GuiError> {
    if let Some(headers) = headers {
        params["headers"] = headers.wire();
    }
    with_signature(&mut params, signature, no_signature);
    let answer = call(door, method, params, budget, Addressing::Resource)?;
    decode(method, answer)
}

/// A reply (or, with `all`, a reply-all) to the stored message `row_id`.
pub fn draft_reply_on(
    door: &Door,
    account: &str,
    row_id: i64,
    all: bool,
    headers: Option<&DraftHeaders>,
    signature: Option<&str>,
    no_signature: bool,
) -> Result<DraftCreated, GuiError> {
    draft_from_row_on(
        door,
        "draft.reply",
        json!({"account": account, "source": {"row_id": row_id}, "all": all}),
        headers,
        signature,
        no_signature,
        DRAFT_BUDGET,
    )
}

/// A forward of `source`, carrying its attachments, or with `as_attachment`
/// the message itself as its `.eml` (the TUI's `cF`, `mp draft forward
/// --as-attachment`, PERSO-174), which may come from the server first and
/// waits as long as an export does. A server-only hit is forwarded by the
/// daemon from the server's copy, ingesting nothing, with the forward
/// wizard's headers as a stored row's is (PERSO-155).
#[allow(clippy::too_many_arguments)]
pub fn draft_forward_on(
    door: &Door,
    account: &str,
    source: &crate::attachments::MessageSource,
    as_attachment: bool,
    headers: Option<&DraftHeaders>,
    signature: Option<&str>,
    no_signature: bool,
) -> Result<DraftCreated, GuiError> {
    let mut params = json!({"account": account, "source": source.draft_source()});
    if as_attachment {
        params["as_attachment"] = json!(true);
    }
    let budget = match (as_attachment, source) {
        (false, crate::attachments::MessageSource::Row { .. }) => DRAFT_BUDGET,
        _ => crate::attachments::EML_BUDGET,
    };
    draft_from_row_on(
        door,
        "draft.forward",
        params,
        headers,
        signature,
        no_signature,
        budget,
    )
}

/// A reply or reply-all to a message the store holds no row for (a
/// server-only search hit), built from the hit itself. It carries no
/// attachments; a forward of the same hit is [`draft_forward_on`]'s.
pub fn draft_from_message_on(
    door: &Door,
    account: &str,
    kind: DraftKind,
    message: &DraftMessage,
) -> Result<DraftCreated, GuiError> {
    let params = json!({"account": account, "kind": kind, "message": message});
    let answer = call(
        door,
        "draft.create_from_message",
        params,
        DRAFT_BUDGET,
        Addressing::Params,
    )?;
    decode("draft.create_from_message", answer)
}

/// Where the draft `id` is now, from a fresh scan of the drafts directory.
pub fn draft_path_on(door: &Door, account: &str, id: &str) -> Result<DraftLocation, GuiError> {
    let answer = call(
        door,
        "draft.path",
        json!({"account": account, "id": id}),
        DRAFT_QUERY_BUDGET,
        Addressing::Resource,
    )?;
    decode("draft.path", answer)
}

/// One draft's diagnostics: an invalid draft is an answer, not a refusal.
pub fn draft_validate_on(
    door: &Door,
    account: &str,
    id: &str,
) -> Result<DraftValidation, GuiError> {
    let answer = call(
        door,
        "draft.validate",
        json!({"account": account, "id": id}),
        DRAFT_QUERY_BUDGET,
        Addressing::Resource,
    )?;
    decode("draft.validate", answer)
}

/// What a send of the draft `id` would send, with the whole body: the
/// reader pane has room for it, where the CLI's dry run cuts it at 500
/// characters (`full`, PERSO-101).
pub fn draft_preview_on(door: &Door, account: &str, id: &str) -> Result<DraftPreview, GuiError> {
    let answer = call(
        door,
        "draft.preview",
        json!({"account": account, "id": id, "full": true}),
        DRAFT_QUERY_BUDGET,
        Addressing::Resource,
    )?;
    decode("draft.preview", answer)
}

/// A per-draft refusal of `draft.approve` or `draft.demote`: an id nothing
/// resolves to or a sent draft (`-32602`), or a file that does not parse
/// (`-32010`).
fn about_one_draft(error: &GuiError) -> bool {
    about_one_row(error)
        || matches!(
            error,
            GuiError::Protocol {
                code: Some(-32010),
                ..
            }
        )
}

/// One call that keeps a `-32010` refusal's `draft.invalid` payload, its
/// `data`, beside the error the rest of the layer classifies.
fn call_keeping_invalid(
    door: &Door,
    method: &str,
    params: Value,
) -> Result<Value, (GuiError, Option<Box<DraftInvalid>>)> {
    door.call_within(method, params, DRAFT_QUERY_BUDGET)
        .map_err(|e| {
            let invalid = mp_client::session::refusal(&e)
                .filter(|refused| refused.code == mp_protocol::ErrorCode::DraftInvalid.code())
                .and_then(|refused| refused.data.clone())
                .and_then(|data| serde_json::from_value(data).ok())
                .map(Box::new);
            (GuiError::from_call(&e, Addressing::Resource), invalid)
        })
}

/// `draft.approve` or `draft.demote` over `ids`, one call per id in order.
fn draft_status_on(
    door: &Door,
    method: &str,
    account: &str,
    ids: &[String],
) -> Result<DraftStatusBatch, GuiError> {
    let mut invalid = std::collections::BTreeMap::new();
    let (done, failed) = each_of_by(ids, about_one_draft, |id| {
        let answer = call_keeping_invalid(door, method, json!({"account": account, "id": id}))
            .map_err(|(error, payload)| {
                if let Some(payload) = payload {
                    invalid.insert(id.clone(), *payload);
                }
                error
            })?;
        decode::<DraftStatusChanged>(method, answer)
    })?;
    Ok(DraftStatusBatch {
        done,
        failed: failed
            .into_iter()
            .map(|(id, error)| DraftStatusFailure {
                invalid: invalid.remove(&id),
                id,
                error,
            })
            .collect(),
    })
}

/// Approve every draft of `ids`: a queued send for `send.approved`.
pub fn draft_approve_on(
    door: &Door,
    account: &str,
    ids: &[String],
) -> Result<DraftStatusBatch, GuiError> {
    draft_status_on(door, "draft.approve", account, ids)
}

/// Put every draft of `ids` back to `draft`.
pub fn draft_demote_on(
    door: &Door,
    account: &str,
    ids: &[String],
) -> Result<DraftStatusBatch, GuiError> {
    draft_status_on(door, "draft.demote", account, ids)
}

/// The signatures a draft of `account` can carry, and its default:
/// `signature.list`, which the fixture answers too.
pub fn signature_list_on(door: &Door, account: &str) -> Result<SignatureListing, GuiError> {
    let answer = call(
        door,
        "signature.list",
        json!({"account": account}),
        DRAFT_QUERY_BUDGET,
        Addressing::Resource,
    )?;
    decode("signature.list", answer)
}

/// Rewrite the recipients (and, unless `keep_subject`, the subject) of the
/// draft `id` in place: the daemon's `draft.set_headers`, the call the TUI's
/// `ce` makes. The body is not touched and the signature is not re-spliced;
/// the daemon's watcher publishes the change as `draft.changed`.
pub fn draft_set_recipients_on(
    door: &Door,
    account: &str,
    id: &str,
    headers: &DraftHeaders,
    keep_subject: bool,
) -> Result<DraftLocation, GuiError> {
    let mut wire = headers.wire();
    if keep_subject {
        if let Some(fields) = wire.as_object_mut() {
            fields.remove("subject");
        }
    }
    let answer = call(
        door,
        mp_protocol::draft::METHOD_DRAFT_SET_HEADERS,
        json!({"account": account, "id": id, "headers": wire}),
        MUTATION_BUDGET,
        Addressing::Resource,
    )?;
    decode(mp_protocol::draft::METHOD_DRAFT_SET_HEADERS, answer)
}

/// Settle the drafts-mirror conflict of `id` (the conflict copy, or a draft
/// with exactly one) for the `keep` side, `local` or `server`: the daemon's
/// `draft.resolve`, the call the TUI's `cL` and `cS` make (PERSO-395).
pub fn draft_resolve_on(
    door: &Door,
    account: &str,
    id: &str,
    keep: &str,
) -> Result<DraftResolved, GuiError> {
    let answer = call(
        door,
        mp_protocol::draft::METHOD_DRAFT_RESOLVE,
        json!({"account": account, "id": id, "keep": keep}),
        MUTATION_BUDGET,
        Addressing::Resource,
    )?;
    decode(mp_protocol::draft::METHOD_DRAFT_RESOLVE, answer)
}

/// Every hold the daemon carries, or `account`'s.
pub fn send_hold_status_on(door: &Door, account: Option<&str>) -> Result<HoldListing, GuiError> {
    let params = match account {
        Some(account) => json!({"account": account}),
        None => json!({}),
    };
    let answer = call(
        door,
        "send.hold_status",
        params,
        HOLD_BUDGET,
        Addressing::Params,
    )?;
    serde_json::from_value(answer)
        .map_err(|e| GuiError::protocol(format!("send.hold_status did not decode: {e}")))
}

/// Stop one hold, from whichever client armed it. A hold that already fired
/// or never was is `not_found`: a cancel is not a recall.
pub fn send_cancel_hold_on(door: &Door, operation_id: &str) -> Result<HoldCancelled, GuiError> {
    let answer = call(
        door,
        "send.cancel_hold",
        json!({"operation_id": operation_id}),
        HOLD_BUDGET,
        Addressing::Resource,
    )?;
    serde_json::from_value(answer)
        .map_err(|e| GuiError::protocol(format!("send.cancel_hold did not decode: {e}")))
}

/// Start a sync pass of `account` and await it like a server search: it ends
/// with `operation.finished`, `operation_settled` or `operation_dropped`, and
/// the pass itself publishes `sync.completed` to every client.
pub fn sync_trigger_on(
    session: &SessionHandle,
    door: &Door,
    account: &str,
    mode: SyncMode,
) -> Result<OperationStarted, GuiError> {
    let operation_id = session.start_operation(
        door,
        mode.method(),
        json!({"account": account}),
        PendingKind::Sync,
        START_BUDGET,
    )?;
    Ok(OperationStarted { operation_id })
}

/// Send the draft `id` of `account`, the TUI's `x` (SND-03): the draft is
/// validated first, and a `draft` status is approved before `send.draft`,
/// so a draft that fails validation keeps its status. A refused approve
/// stops here, with the `draft.invalid` payload for a file that does not
/// parse; a send the daemon refuses to start leaves the approval in place,
/// as the TUI's does.
pub fn send_draft_on(
    session: &SessionHandle,
    door: &Door,
    account: &str,
    id: &str,
    hold: bool,
) -> Result<SendStarted, SendRefusal> {
    let answer = call(
        door,
        "draft.list",
        json!({"account": account}),
        DRAFT_QUERY_BUDGET,
        Addressing::Resource,
    )?;
    let listing: DraftListing = decode("draft.list", answer)?;
    let entry = listing.drafts.into_iter().find(|d| d.id == id);
    if let Some(entry) = &entry {
        let validation = draft_validate_on(door, account, id)?;
        if let Some(report) = validation.reports.iter().find(|r| r.id == id && !r.valid) {
            return Err(GuiError::Protocol {
                message: format!(
                    "{} does not validate: {}",
                    entry.selector,
                    report.error.as_deref().unwrap_or("no reason given")
                ),
                code: None,
            }
            .into());
        }
    }
    // A draft the listing does not show is approved too: the daemon's
    // refusal says whether it does not parse (`-32010`) or does not exist.
    let approve = entry.as_ref().is_none_or(|e| e.status != "approved");
    if approve {
        let approved =
            call_keeping_invalid(door, "draft.approve", json!({"account": account, "id": id}));
        if let Err((error, invalid)) = approved {
            return Err(SendRefusal { invalid, error });
        }
    }
    let (operation_id, answer) = session.start_operation_answer(
        door,
        "send.draft",
        json!({"account": account, "id": id, "hold": hold}),
        PendingKind::Send,
        START_BUDGET,
    )?;
    Ok(SendStarted {
        operation_id,
        held: answer["held"] == true,
        approved: approve,
    })
}

/// The unfinished rows of `account`'s outbox, `mp outbox list`. An account
/// with no store answers `ever_used: false`, which is not an error.
pub fn outbox_list_on(door: &Door, account: &str) -> Result<OutboxListing, GuiError> {
    let answer = call(
        door,
        "send.outbox_list",
        json!({"account": account}),
        DRAFT_QUERY_BUDGET,
        Addressing::Resource,
    )?;
    decode("send.outbox_list", answer)
}

/// Retry the outbox row `row_id`, `mp outbox retry`: an operation the GUI
/// awaits as `outbox_retry`, whose `result` is an `OutboxRetryOutcome`. The
/// daemon admits a `failed` row and a `sent_pending_append` row whose APPEND
/// was attempted, and refuses anything else with `-32602`.
pub fn outbox_retry_on(
    session: &SessionHandle,
    door: &Door,
    account: &str,
    row_id: i64,
) -> Result<OperationStarted, GuiError> {
    let operation_id = session.start_operation(
        door,
        "send.outbox_retry",
        json!({"account": account, "row_id": row_id}),
        PendingKind::OutboxRetry,
        START_BUDGET,
    )?;
    Ok(OperationStarted { operation_id })
}

/// Drop the outbox row `row_id` and release its bytes, `mp outbox discard`:
/// one committed command. A row that is gone is `not_found`.
pub fn outbox_discard_on(
    door: &Door,
    account: &str,
    row_id: i64,
) -> Result<OutboxDiscarded, GuiError> {
    let answer = call(
        door,
        "send.outbox_discard",
        json!({"account": account, "row_id": row_id}),
        MUTATION_BUDGET,
        Addressing::Resource,
    )?;
    decode("send.outbox_discard", answer)
}

/// Send every approved draft of `account`, the TUI's `cX`: one operation,
/// whose hold names the first draft it would send.
pub fn send_approved_on(
    session: &SessionHandle,
    door: &Door,
    account: &str,
    hold: bool,
) -> Result<SendStarted, GuiError> {
    let (operation_id, answer) = session.start_operation_answer(
        door,
        "send.approved",
        json!({"account": account, "hold": hold}),
        PendingKind::SendApproved,
        START_BUDGET,
    )?;
    Ok(SendStarted {
        operation_id,
        held: answer["held"] == true,
        approved: false,
    })
}

// ---------------------------------------------------------------------------
// The commands
// ---------------------------------------------------------------------------

/// Register the ordered event channel; see `session::GuiEvent`.
#[tauri::command(rename_all = "snake_case")]
pub fn subscribe_events(session: State<'_, SessionHandle>, on_event: Channel<GuiEvent>) {
    let session = session.inner().clone();
    // The claim is taken here, on the IPC thread and so in call order; the
    // subscription itself runs off it, since it waits for the pump lock and
    // takes a bootstrap. Under React StrictMode two calls race to that lock,
    // and the claim is what makes the later one the sink.
    let claim = session.claim_subscription();
    tauri::async_runtime::spawn_blocking(move || {
        session.subscribe_claimed(claim, Box::new(move |event| on_event.send(event).is_ok()));
    });
}

#[tauri::command(rename_all = "snake_case")]
pub fn connection_status(session: State<'_, SessionHandle>) -> ConnectionStatus {
    session.status()
}

/// Try the connection again after a failure (no-op while connected).
#[tauri::command(rename_all = "snake_case")]
pub fn retry_connect(session: State<'_, SessionHandle>) {
    session.start();
}

/// A fresh `state.bootstrap`, also sent on the event channel as
/// `rebootstrapped` with `cause: "requested"`.
#[tauri::command(rename_all = "snake_case")]
pub async fn bootstrap(session: State<'_, SessionHandle>) -> Result<Bootstrap, GuiError> {
    with_door(&session, |s, door| s.bootstrap(door)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_accounts(
    session: State<'_, SessionHandle>,
) -> Result<Vec<AccountInfo>, GuiError> {
    with_door(&session, |s, door| {
        list_accounts_on(door, s.last_bootstrap().as_ref())
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_mailboxes(
    session: State<'_, SessionHandle>,
    account: String,
) -> Result<MailboxListing, GuiError> {
    with_door(&session, move |s, door| {
        list_mailboxes_on(door, s.last_bootstrap().as_ref(), &account)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_messages(
    session: State<'_, SessionHandle>,
    account: String,
    mailbox: String,
    conversations: Option<bool>,
) -> Result<MessageList, GuiError> {
    with_door(&session, move |_, door| {
        if conversations.unwrap_or(false) {
            list_conversations_on(door, &account, &mailbox)
        } else {
            list_messages_on(door, &account, &mailbox)
        }
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_thread(
    session: State<'_, SessionHandle>,
    account: String,
    row_id: i64,
    mailbox: String,
) -> Result<ThreadListing, GuiError> {
    with_door(&session, move |_, door| {
        message_thread_on(door, &account, row_id, &mailbox)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_text(
    session: State<'_, SessionHandle>,
    account: String,
    row_id: i64,
    body_limit: Option<usize>,
) -> Result<MessageText, GuiError> {
    with_door(&session, move |_, door| {
        message_text_on(door, &account, row_id, body_limit)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_html_meta(
    session: State<'_, SessionHandle>,
    account: String,
    row_id: i64,
) -> Result<MessageMeta, GuiError> {
    with_door(&session, move |_, door| {
        message_html_meta_on(door, &account, row_id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn search_local(
    session: State<'_, SessionHandle>,
    params: LocalSearchParams,
) -> Result<LocalSearchAnswer, GuiError> {
    with_door(&session, move |_, door| search_local_on(door, &params)).await
}

/// The Server Search form as a query, with no daemon call: the parse is
/// `mp-core`'s, the one the daemon runs on what it is sent.
#[tauri::command(rename_all = "snake_case")]
pub fn search_query(form: SearchForm) -> SearchPlan {
    search_plan(&form)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn search_server_start(
    session: State<'_, SessionHandle>,
    params: ServerSearchParams,
) -> Result<OperationStarted, GuiError> {
    with_door(&session, move |s, door| {
        search_server_start_on(s, door, &params)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn search_server_cancel(
    session: State<'_, SessionHandle>,
    operation_id: String,
) -> Result<CancelOutcome, GuiError> {
    with_door(&session, move |s, door| {
        search_server_cancel_on(s, door, &operation_id)
    })
    .await
}

/// Cancel an operation this window awaits, which stays awaited until its
/// `cancelled` finish: a contact rebuild, an RSVP, an invitation send, a
/// sign-in.
#[tauri::command(rename_all = "snake_case")]
pub async fn operation_cancel(
    session: State<'_, SessionHandle>,
    operation_id: String,
) -> Result<CancelOutcome, GuiError> {
    with_door(&session, move |_, door| {
        operation_cancel_on(door, &operation_id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_fetch(
    session: State<'_, SessionHandle>,
    account: String,
    mailbox: String,
    message_id: String,
) -> Result<FetchOutcome, GuiError> {
    with_door(&session, move |session, door| {
        message_fetch_on(session, door, &account, &mailbox, &message_id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_archive(
    session: State<'_, SessionHandle>,
    account: String,
    row_ids: Vec<i64>,
) -> Result<MutationBatch, GuiError> {
    with_door(&session, move |_, door| {
        message_archive_on(door, &account, &row_ids)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_delete(
    session: State<'_, SessionHandle>,
    account: String,
    row_ids: Vec<i64>,
) -> Result<MutationBatch, GuiError> {
    with_door(&session, move |_, door| {
        message_delete_on(door, &account, &row_ids)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_move(
    session: State<'_, SessionHandle>,
    account: String,
    row_ids: Vec<i64>,
    destination: String,
) -> Result<MutationBatch, GuiError> {
    with_door(&session, move |_, door| {
        message_move_on(door, &account, &row_ids, &destination)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_set_flag(
    session: State<'_, SessionHandle>,
    account: String,
    row_ids: Vec<i64>,
    flagged: bool,
) -> Result<MutationBatch, GuiError> {
    with_door(&session, move |_, door| {
        message_set_flag_on(door, &account, &row_ids, flagged)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn message_set_read(
    session: State<'_, SessionHandle>,
    account: String,
    row_ids: Vec<i64>,
    read: bool,
) -> Result<MutationBatch, GuiError> {
    with_door(&session, move |_, door| {
        message_set_read_on(door, &account, &row_ids, read)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_discard(
    session: State<'_, SessionHandle>,
    account: String,
    ids: Vec<String>,
) -> Result<DraftDiscardBatch, GuiError> {
    with_door(&session, move |_, door| {
        draft_discard_on(door, &account, &ids)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_create(
    session: State<'_, SessionHandle>,
    account: String,
    name: String,
    signature: Option<String>,
    no_signature: Option<bool>,
    headers: Option<DraftHeaders>,
    body: Option<String>,
) -> Result<DraftCreated, GuiError> {
    with_door(&session, move |_, door| {
        draft_create_on(
            door,
            &account,
            &name,
            signature.as_deref(),
            no_signature.unwrap_or(false),
            headers.as_ref(),
            body.as_deref(),
        )
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_reply(
    session: State<'_, SessionHandle>,
    account: String,
    row_id: i64,
    all: bool,
    headers: Option<DraftHeaders>,
    signature: Option<String>,
    no_signature: Option<bool>,
) -> Result<DraftCreated, GuiError> {
    with_door(&session, move |_, door| {
        draft_reply_on(
            door,
            &account,
            row_id,
            all,
            headers.as_ref(),
            signature.as_deref(),
            no_signature.unwrap_or(false),
        )
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_forward(
    session: State<'_, SessionHandle>,
    account: String,
    source: crate::attachments::MessageSource,
    as_attachment: Option<bool>,
    headers: Option<DraftHeaders>,
    signature: Option<String>,
    no_signature: Option<bool>,
) -> Result<DraftCreated, GuiError> {
    with_door(&session, move |_, door| {
        draft_forward_on(
            door,
            &account,
            &source,
            as_attachment.unwrap_or(false),
            headers.as_ref(),
            signature.as_deref(),
            no_signature.unwrap_or(false),
        )
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_from_message(
    session: State<'_, SessionHandle>,
    account: String,
    kind: DraftKind,
    message: DraftMessage,
) -> Result<DraftCreated, GuiError> {
    with_door(&session, move |_, door| {
        draft_from_message_on(door, &account, kind, &message)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_path(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
) -> Result<DraftLocation, GuiError> {
    with_door(&session, move |_, door| draft_path_on(door, &account, &id)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_approve(
    session: State<'_, SessionHandle>,
    account: String,
    ids: Vec<String>,
) -> Result<DraftStatusBatch, GuiError> {
    with_door(&session, move |_, door| {
        draft_approve_on(door, &account, &ids)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_demote(
    session: State<'_, SessionHandle>,
    account: String,
    ids: Vec<String>,
) -> Result<DraftStatusBatch, GuiError> {
    with_door(&session, move |_, door| {
        draft_demote_on(door, &account, &ids)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_validate(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
) -> Result<DraftValidation, GuiError> {
    with_door(&session, move |_, door| {
        draft_validate_on(door, &account, &id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_preview(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
) -> Result<DraftPreview, GuiError> {
    with_door(&session, move |_, door| {
        draft_preview_on(door, &account, &id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn signature_list(
    session: State<'_, SessionHandle>,
    account: String,
) -> Result<SignatureListing, GuiError> {
    with_door(&session, move |_, door| signature_list_on(door, &account)).await
}

/// `subject` absent keeps the draft's subject.
#[tauri::command(rename_all = "snake_case")]
#[allow(clippy::too_many_arguments)]
pub async fn draft_set_recipients(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
    to: String,
    cc: String,
    bcc: String,
    subject: Option<String>,
) -> Result<DraftLocation, GuiError> {
    with_door(&session, move |_, door| {
        let keep_subject = subject.is_none();
        let headers = DraftHeaders {
            to,
            cc,
            bcc,
            subject: subject.unwrap_or_default(),
        };
        draft_set_recipients_on(door, &account, &id, &headers, keep_subject)
    })
    .await
}

/// `keep` is `local` or `server`.
#[tauri::command(rename_all = "snake_case")]
pub async fn draft_resolve(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
    keep: String,
) -> Result<DraftResolved, GuiError> {
    with_door(&session, move |_, door| {
        draft_resolve_on(door, &account, &id, &keep)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn send_hold_status(
    session: State<'_, SessionHandle>,
    account: Option<String>,
) -> Result<HoldListing, GuiError> {
    with_door(&session, move |_, door| {
        send_hold_status_on(door, account.as_deref())
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn send_cancel_hold(
    session: State<'_, SessionHandle>,
    operation_id: String,
) -> Result<HoldCancelled, GuiError> {
    with_door(&session, move |_, door| {
        send_cancel_hold_on(door, &operation_id)
    })
    .await
}

/// `hold: true` is what the frontend sends, as the TUI does: the daemon's
/// `email.send_hold_secs` decides the window, `0` meaning none.
#[tauri::command(rename_all = "snake_case")]
pub async fn send_draft(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
    hold: bool,
) -> Result<SendStarted, SendRefusal> {
    let session = session.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let door = session.door(CONNECT_WAIT)?;
        send_draft_on(&session, &door, &account, &id, hold)
    })
    .await
    .map_err(|e| GuiError::internal(format!("the command task failed: {e}")))?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn send_approved(
    session: State<'_, SessionHandle>,
    account: String,
    hold: bool,
) -> Result<SendStarted, GuiError> {
    with_door(&session, move |s, door| {
        send_approved_on(s, door, &account, hold)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn outbox_list(
    session: State<'_, SessionHandle>,
    account: String,
) -> Result<OutboxListing, GuiError> {
    with_door(&session, move |_, door| outbox_list_on(door, &account)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn outbox_retry(
    session: State<'_, SessionHandle>,
    account: String,
    row_id: i64,
) -> Result<OperationStarted, GuiError> {
    with_door(&session, move |s, door| {
        outbox_retry_on(s, door, &account, row_id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn outbox_discard(
    session: State<'_, SessionHandle>,
    account: String,
    row_id: i64,
) -> Result<OutboxDiscarded, GuiError> {
    with_door(&session, move |_, door| {
        outbox_discard_on(door, &account, row_id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sync_trigger(
    session: State<'_, SessionHandle>,
    account: String,
    mode: SyncMode,
) -> Result<OperationStarted, GuiError> {
    with_door(&session, move |s, door| {
        sync_trigger_on(s, door, &account, mode)
    })
    .await
}

/// `mp daemon restart`. The frontend asks the user first; this just does it.
/// In fixture mode it simulates a daemon restart instead.
#[tauri::command(rename_all = "snake_case")]
pub async fn restart_daemon(session: State<'_, SessionHandle>) -> Result<(), GuiError> {
    let session = session.inner().clone();
    blocking(move || {
        if let Some(fixture) = session.fixture() {
            return fixture.simulate("restart").map_err(GuiError::internal);
        }
        connector::restart_daemon_blocking()?;
        // A session that never came up (version mismatch, no daemon) starts
        // now; a live one reconnects on its own.
        session.start();
        Ok(())
    })
    .await
}

/// Every URL the webview refused since the last call; the log is cleared.
#[tauri::command(rename_all = "snake_case")]
pub fn intercepted_urls(log: State<'_, InterceptLog>) -> Vec<InterceptedUrl> {
    log.drain()
}

/// Open an http, https or mailto URL in the user's default handler. Only on
/// an explicit user action; `MP_DESKTOP_STUB_OPENER=1` records it instead.
#[tauri::command(rename_all = "snake_case")]
pub fn open_external(
    app: AppHandle,
    log: State<'_, InterceptLog>,
    url: String,
) -> Result<(), GuiError> {
    let parsed =
        tauri::Url::parse(&url).map_err(|e| GuiError::protocol(format!("not a URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return Err(GuiError::protocol(format!(
            "refusing to open a `{}` URL",
            parsed.scheme()
        )));
    }
    if std::env::var_os(STUB_OPENER_ENV).is_some_and(|v| !v.is_empty() && v != "0") {
        log.push(InterceptedUrl::now(
            parsed.to_string(),
            InterceptSource::OpenExternalStub,
        ));
        tracing::info!("[open] stubbed: {parsed}");
        return Ok(());
    }
    tracing::info!("[open] {parsed}");
    app.opener()
        .open_url(parsed.as_str(), None::<&str>)
        .map_err(|e| GuiError::internal(format!("could not open {parsed}: {e}")))
}

#[tauri::command(rename_all = "snake_case")]
pub fn version_info(app: AppHandle, session: State<'_, SessionHandle>) -> VersionInfo {
    VersionInfo {
        app_version: bundle_version(app.package_info()),
        protocol_min: PROTOCOL_MIN,
        protocol_max: PROTOCOL_MAX,
        daemon: if session.is_fixture() {
            None
        } else {
            connector::last_hello()
        },
        fixture: session.is_fixture(),
        profile: mp_core::profile::active(),
    }
}

/// The bundle's version, `tauri.conf.json`'s, which `pnpm bundle` stamps with
/// `mp`'s and the updater compares (`updates::current_version`), rather than
/// the desktop crate's own `CARGO_PKG_VERSION`, which stays `0.1.0`. The GUI's
/// `initialize` announces it too (`connector::set_app_version`).
pub(crate) fn bundle_version(info: &tauri::PackageInfo) -> String {
    info.version.to_string()
}

/// Fixture mode only: drive a connection state (`disconnect`, `reconnect`,
/// `restart`, `resync`, `new_mail`, `shutdown`), a rolled-back drain
/// (`rollback`, `rollback:<n>`), a send hold (`hold`) or a save in the
/// editor of the newest opened draft (`editor_save`, `editor_invalid`).
#[tauri::command(rename_all = "snake_case")]
pub fn fixture_simulate(session: State<'_, SessionHandle>, what: String) -> Result<(), GuiError> {
    let fixture = session
        .fixture()
        .ok_or_else(|| GuiError::protocol("fixture_simulate works in fixture mode only"))?;
    fixture.simulate(&what).map_err(GuiError::protocol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::Fixture;
    use std::sync::Arc;

    /// `version_info` reports the version the bundle carries, not the crate's.
    #[test]
    fn the_app_version_is_the_bundle_version() {
        let info = tauri::PackageInfo {
            name: "mailypoppins".to_string(),
            version: "0.11.0".parse().expect("a semver version"),
            authors: "",
            description: "",
            crate_name: "mp-desktop",
        };
        assert_eq!(bundle_version(&info), "0.11.0");
        assert_ne!(bundle_version(&info), env!("CARGO_PKG_VERSION"));
    }

    fn door() -> Door {
        let (tx, _rx) = std::sync::mpsc::channel();
        Door::Fixture(Arc::new(Fixture::load(tx).expect("fixture")))
    }

    /// A fixture door and the fixture behind it, its events dropped.
    fn fixture_door() -> (Door, Arc<Fixture>) {
        let (tx, rx) = std::sync::mpsc::channel();
        // Keep the receiver alive so the fixture's sends do not fail.
        std::mem::forget(rx);
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        (Door::Fixture(Arc::clone(&fixture)), fixture)
    }

    fn rows_of(d: &Door, account: &str, mailbox: &str) -> Vec<MessageListRow> {
        match list_messages_on(d, account, mailbox).expect("list") {
            MessageList::Messages { rows, .. } => rows,
            other => panic!("expected messages, got {other:?}"),
        }
    }

    fn ids_of(d: &Door, account: &str, mailbox: &str) -> Vec<i64> {
        rows_of(d, account, mailbox).iter().map(|r| r.id).collect()
    }

    /// Every mutation call the fixture saw went out with `settle: false`.
    fn assert_queued(fixture: &Fixture, method: &str, count: usize) {
        let calls: Vec<Value> = fixture
            .calls()
            .into_iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p)
            .collect();
        assert_eq!(calls.len(), count, "{method} calls");
        assert!(
            calls.iter().all(|p| p["settle"] == false),
            "{method} went out without settle: false: {calls:?}"
        );
    }

    #[test]
    fn fetch_ingests_a_server_only_message_once_and_then_says_it_is_present() {
        let (tx, rx) = std::sync::mpsc::channel();
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        let (session, d) = SessionHandle::pumping(Arc::clone(&fixture), rx);
        let id = "<server-only@fixture.example>";
        assert!(!rows_of(&d, "work", "archive")
            .iter()
            .any(|r| r.message_id == id));
        let fetched = message_fetch_on(&session, &d, "work", "Archive", id).expect("fetch");
        assert!(!fetched.already_present);
        assert_eq!(fetched.mailbox, "archive");
        assert_eq!(
            fetched.selector,
            "mp://work/archive/server-only@fixture.example"
        );
        let row = rows_of(&d, "work", "archive")
            .into_iter()
            .find(|r| r.id == fetched.row_id)
            .expect("the fetched row is listed");
        assert_eq!(row.message_id, id);
        let again = message_fetch_on(&session, &d, "work", "archive", id).expect("fetch again");
        assert!(again.already_present);
        assert_eq!(again.row_id, fetched.row_id);
        let calls: Vec<Value> = fixture
            .calls()
            .into_iter()
            .filter(|(m, _)| m == "message.fetch")
            .map(|(_, p)| p)
            .collect();
        assert_eq!(
            calls[0],
            json!({"account": "work", "mailbox": "Archive", "message_id": id})
        );
        let gone =
            message_fetch_on(&session, &d, "work", "Archive", "<nowhere@example.com>").unwrap_err();
        assert!(
            gone.message().contains("The fetch failed: no message"),
            "{gone:?}"
        );
        assert!(
            fixture
                .calls()
                .iter()
                .all(|(method, _)| method != "operation.status"),
            "the end is the operation.finished event, not a poll"
        );
        let bad = message_fetch_on(&session, &d, "work", "Nowhere", id).unwrap_err();
        assert!(
            matches!(
                bad,
                GuiError::Protocol {
                    code: Some(-32602),
                    ..
                }
            ),
            "{bad:?}"
        );
    }

    fn not_found_row(failure: &MutationFailure) -> bool {
        matches!(
            failure.error,
            GuiError::NotFound {
                code: Some(-32602),
                ..
            }
        )
    }

    #[test]
    fn an_archive_moves_every_row_in_order_and_queues() {
        let (d, f) = fixture_door();
        let batch = message_archive_on(&d, "work", &[1002, 1001]).expect("archived");
        assert!(batch.failed.is_empty());
        let ids: Vec<i64> = batch.done.iter().map(|a| a.row_id).collect();
        assert_eq!(ids, [1002, 1001], "the list's order");
        let ack = &batch.done[1];
        assert_eq!(
            (ack.account.as_str(), ack.mailbox.as_str()),
            ("work", "inbox")
        );
        assert_eq!(
            ack.moved_to.as_ref().map(|m| m.mailbox.as_str()),
            Some("archive")
        );
        assert_eq!(ack.read, None);
        assert_queued(&f, "message.archive", 2);
        let inbox = ids_of(&d, "work", "inbox");
        assert!(!inbox.contains(&1001) && !inbox.contains(&1002));
        assert_eq!(ids_of(&d, "work", "archive").len(), 5);
        let value = serde_json::to_value(&batch).expect("json");
        assert!(value["done"][0].get("read").is_none(), "absent, not null");
    }

    #[test]
    fn an_unknown_row_fails_alone_and_the_rest_go_ahead() {
        let (d, _f) = fixture_door();
        let batch = message_archive_on(&d, "work", &[1001, 424242, 1002]).expect("batch");
        assert_eq!(batch.done.len(), 2);
        assert_eq!(batch.failed.len(), 1);
        assert_eq!(batch.failed[0].row_id, 424242);
        assert!(not_found_row(&batch.failed[0]));
        let value = serde_json::to_value(&batch.failed[0]).expect("json");
        assert_eq!(value["error"]["kind"], "not_found");
    }

    #[test]
    fn an_unknown_id_of_the_fixture_account_is_not_found_and_an_unknown_account_fails_the_batch() {
        // 1015 is a home row, which the fixture scopes away from work. A live
        // daemon does not: row ids are per-store, and it would act on work's
        // row 1015 if there were one (rust-layer.md, Mutations).
        let (d, _f) = fixture_door();
        let batch = message_delete_on(&d, "work", &[1015]).expect("batch");
        assert!(batch.done.is_empty());
        assert!(not_found_row(&batch.failed[0]));
        assert_eq!(ids_of(&d, "home", "inbox").len(), 4, "home is untouched");
        assert!(matches!(
            message_delete_on(&d, "nobody", &[1001]),
            Err(GuiError::NotFound {
                code: Some(-32005),
                ..
            })
        ));
        let empty = message_delete_on(&d, "work", &[]).expect("nothing to do");
        assert_eq!(empty, MutationBatch::default());
    }

    #[test]
    fn a_delete_removes_the_row() {
        let (d, f) = fixture_door();
        let batch = message_delete_on(&d, "work", &[1009]).expect("deleted");
        assert_eq!(batch.done[0].mailbox, "sent");
        assert_eq!(batch.done[0].moved_to, None);
        assert_queued(&f, "message.delete", 1);
        assert!(!ids_of(&d, "work", "sent").contains(&1009));
        assert!(matches!(
            message_text_on(&d, "work", 1009, None),
            Err(GuiError::NotFound { .. })
        ));
    }

    #[test]
    fn a_move_lands_in_the_destination_by_slug_or_label() {
        let (d, f) = fixture_door();
        let batch = message_move_on(&d, "home", &[1015], "Newsletters").expect("moved");
        let moved = batch.done[0].moved_to.clone().expect("moved_to");
        assert_eq!(moved.mailbox, "newsletters");
        assert_eq!(
            moved.selector, "mp://home/newsletters/dinner-on-saturday-1015@fixture.example",
            "the canonical selector, the bare Message-ID, as the daemon answers (PERSO-210)"
        );
        assert!(ids_of(&d, "home", "newsletters").contains(&1015));
        let meta = message_html_meta_on(&d, "home", 1015).expect("meta");
        assert_eq!(meta.mailbox, "newsletters");
        assert_eq!(
            meta.selector, "mp://home/newsletters/dinner-on-saturday-1015@fixture.example",
            "the row's own selector, the same as moved_to's"
        );
        assert_queued(&f, "message.move", 1);
        let calls = f.calls();
        let call = calls
            .iter()
            .find(|(m, _)| m == "message.move")
            .expect("call");
        assert_eq!(call.1["destination"], "Newsletters");

        let refused = message_move_on(&d, "home", &[1016], "drafts").expect("batch");
        assert!(refused.done.is_empty() && not_found_row(&refused.failed[0]));
        let refused = message_move_on(&d, "home", &[1016], "nowhere").expect("batch");
        assert!(refused.failed[0].error.message().contains("not a mailbox"));
    }

    /// The account badge counts received mail only: a counts-only folder (the
    /// trash, a label) is listed with the server's counts and left out of the
    /// sums (#0141).
    #[test]
    fn account_totals_leave_counts_only_folders_out() {
        let mailbox = |slug: &str, policy: FolderPolicy, total: u64, unread: u64| MailboxInfo {
            slug: slug.to_string(),
            label: slug.to_string(),
            role: "other".to_string(),
            kind: MailboxKind::Extra,
            server: Some(slug.to_string()),
            policy,
            total,
            unread,
            badge: total,
        };
        let listed = [
            mailbox("inbox", FolderPolicy::Sync, 10, 2),
            mailbox("Spesen", FolderPolicy::Sync, 5, 1),
            mailbox("Deleted Items", FolderPolicy::StatusOnly, 1200, 40),
            mailbox("Labels/AI", FolderPolicy::StatusOnly, 12, 3),
        ];
        assert_eq!(received_totals(&listed), (15, 3));
        assert_eq!(MailboxKind::from_role("trash"), MailboxKind::Trash);
        assert_eq!(MailboxKind::from_role("junk"), MailboxKind::Junk);
    }

    #[test]
    fn flag_and_read_set_the_state_they_name() {
        let (d, f) = fixture_door();
        let unread_before = list_mailboxes_on(&d, None, "work")
            .expect("mailboxes")
            .mailboxes[0]
            .unread;
        let flagged = message_set_flag_on(&d, "work", &[1001, 1002], true).expect("flagged");
        assert!(flagged.done.iter().all(|a| a.flagged == Some(true)));
        assert!(message_html_meta_on(&d, "work", 1002)
            .expect("meta")
            .flags
            .contains(&"flagged".to_string()));
        let unread = message_set_read_on(&d, "work", &[1001], false).expect("unread");
        assert_eq!(unread.done[0].read, Some(false));
        let row = rows_of(&d, "work", "inbox")
            .into_iter()
            .find(|r| r.id == 1001)
            .expect("1001");
        assert!(!row.flags.seen && row.flags.flagged);
        let calls = f.calls();
        assert_queued(&f, "message.set_flag", 2);
        assert_queued(&f, "message.set_read", 1);
        let read_call = calls
            .iter()
            .find(|(m, _)| m == "message.set_read")
            .expect("call");
        assert_eq!(read_call.1["read"], false);
        let listing = list_mailboxes_on(&d, None, "work").expect("mailboxes");
        assert_eq!(
            listing.mailboxes[0].unread,
            unread_before + 1,
            "1001 joins the unread"
        );
    }

    #[test]
    fn a_batch_stops_at_an_error_about_the_whole_batch() {
        let unavailable = || GuiError::Timeout {
            message: "slow".into(),
        };
        let (done, failed) = each_of(
            &[1, 2, 3],
            |&i| {
                if i == 1 {
                    Ok(i)
                } else {
                    Err(unavailable())
                }
            },
        )
        .expect("one went");
        assert_eq!(done, [1]);
        let failed: Vec<i32> = failed.into_iter().map(|(i, _)| i).collect();
        assert_eq!(failed, [2, 3], "the rest are reported, not dropped");
        assert!(each_of(&[1, 2], |_| Err::<i32, _>(unavailable())).is_err());
    }

    #[test]
    fn an_account_that_is_not_ready_rejects_the_batch_after_one_call() {
        let mut calls = 0;
        let result = each_of(&[1, 2, 3], |_| {
            calls += 1;
            Err::<i32, _>(GuiError::from_call_text(
                "message.archive: the daemon refused the call: account_not_ready: work (-32006)",
                Addressing::Resource,
            ))
        });
        assert!(
            matches!(
                result,
                Err(GuiError::Protocol {
                    code: Some(-32006),
                    ..
                })
            ),
            "{result:?}"
        );
        assert_eq!(calls, 1, "no round trip for the rows after it");
    }

    #[test]
    fn drafts_are_discarded_one_by_one() {
        let (d, _f) = fixture_door();
        let batch = draft_discard_on(
            &d,
            "work",
            &["offsite-note".to_string(), "no-such-draft".to_string()],
        )
        .expect("batch");
        assert_eq!(batch.done.len(), 1);
        assert_eq!(batch.done[0].selector, "mp://work/drafts/offsite-note");
        assert_eq!(batch.failed[0].id, "no-such-draft");
        match list_messages_on(&d, "work", "drafts").expect("drafts") {
            MessageList::Drafts { listing, .. } => assert_eq!(listing.drafts.len(), 1),
            other => panic!("expected drafts, got {other:?}"),
        }
        assert!(matches!(
            draft_discard_on(&d, "nobody", &["x".to_string()]),
            Err(GuiError::NotFound { .. })
        ));
    }

    #[test]
    fn holds_are_listed_and_cancelled_once() {
        let (d, _f) = fixture_door();
        let all = send_hold_status_on(&d, None).expect("status");
        assert_eq!(all.holds.len(), 1);
        assert!(send_hold_status_on(&d, Some("home"))
            .expect("home")
            .holds
            .is_empty());
        let id = all.holds[0].operation_id.clone();
        let cancelled = send_cancel_hold_on(&d, &id).expect("cancelled");
        assert!(cancelled.cancelled);
        assert_eq!(cancelled.operation_id, id);
        assert!(send_hold_status_on(&d, None)
            .expect("status")
            .holds
            .is_empty());
        assert!(matches!(
            send_cancel_hold_on(&d, &id),
            Err(GuiError::NotFound {
                code: Some(-32602),
                ..
            })
        ));
    }

    #[test]
    fn a_sync_is_awaited_as_a_sync() {
        let (d, f) = fixture_door();
        let session = SessionHandle::new(true);
        let started = sync_trigger_on(&session, &d, "work", SyncMode::Full).expect("started");
        assert_eq!(session.pending(), vec![started.operation_id.clone()]);
        let (method, params) = f.calls().last().cloned().expect("call");
        assert_eq!(
            (method.as_str(), params),
            ("sync.full", json!({"account": "work"}))
        );
        assert!(matches!(
            sync_trigger_on(&session, &d, "nobody", SyncMode::Quick),
            Err(GuiError::NotFound { .. })
        ));
        assert_eq!(
            serde_json::to_value(SyncMode::Quick).expect("json"),
            json!("quick")
        );
    }

    #[test]
    fn accounts_merge_the_config_and_the_snapshot() {
        let d = door();
        let b: Bootstrap = serde_json::from_value(
            d.call_within("state.bootstrap", json!({}), LIST_BUDGET)
                .expect("b"),
        )
        .expect("decodes");
        let accounts = list_accounts_on(&d, Some(&b)).expect("accounts");
        assert_eq!(accounts.len(), 2);
        assert!(accounts[0].default);
        assert_eq!(accounts[1].sync_health, SyncHealthState::Failed);
        assert_eq!(accounts[1].outbox.queued, 1);
    }

    #[test]
    fn mailboxes_carry_kind_and_totals() {
        let listing = list_mailboxes_on(&door(), None, "work").expect("mailboxes");
        assert_eq!(listing.mailboxes.len(), 4);
        assert_eq!(listing.mailboxes[1].kind, MailboxKind::Drafts);
        assert_eq!(listing.total, 8 + 2 + 4 + 3);
        assert!(matches!(
            list_mailboxes_on(&door(), None, "nobody"),
            Err(GuiError::NotFound { .. })
        ));
    }

    #[test]
    fn the_drafts_mailbox_branches_to_the_draft_listing() {
        let d = door();
        match list_messages_on(&d, "work", "drafts").expect("drafts") {
            MessageList::Drafts { listing, .. } => {
                assert_eq!(listing.drafts.len(), 2);
                // The row carries the file's bcc, which `ce` fills its dialog from.
                let bcc = |id: &str| {
                    listing
                        .drafts
                        .iter()
                        .find(|r| r.id == id)
                        .and_then(|r| r.bcc.clone())
                };
                assert_eq!(bcc("angebot-antwort"), None);
                assert_eq!(bcc("offsite-note"), None);
            }
            other => panic!("expected drafts, got {other:?}"),
        }
        match list_messages_on(&d, "work", "inbox").expect("inbox") {
            MessageList::Messages { rows, total, .. } => {
                assert_eq!(rows.len(), 8);
                assert_eq!(total, 8);
            }
            other => panic!("expected messages, got {other:?}"),
        }
        let value =
            serde_json::to_value(list_messages_on(&d, "work", "drafts").expect("d")).expect("json");
        assert_eq!(value["kind"], "drafts");
    }

    /// Conversation mode (#0142): the inbox lists one row per conversation,
    /// the canned offsite thread as one row of three with the draft marker
    /// and the date of its later sent reply; Sent lists the same thread; the
    /// expansion names four members oldest first; Drafts stays flat.
    #[test]
    fn conversation_mode_lists_and_expands_the_canned_thread() {
        let d = door();
        let inbox = match list_conversations_on(&d, "work", "inbox").expect("inbox") {
            MessageList::Conversations { rows, total, .. } => {
                assert_eq!(total, 8, "one conversation per inbox message");
                rows
            }
            other => panic!("expected conversations, got {other:?}"),
        };
        let offsite = inbox
            .iter()
            .find(|r| r.member_ids == [1007])
            .expect("the offsite thread");
        assert_eq!(offsite.count, 3);
        assert!(offsite.has_draft);
        assert_eq!(offsite.date_sort, "2026-09-27T09:20:00");
        assert_eq!(offsite.mailboxes, ["inbox", "sent"]);
        let value = serde_json::to_value(list_conversations_on(&d, "work", "inbox").expect("i"))
            .expect("json");
        assert_eq!(value["kind"], "conversations");

        match list_conversations_on(&d, "work", "sent").expect("sent") {
            MessageList::Conversations { rows, .. } => {
                let sent = rows
                    .iter()
                    .find(|r| r.thread_id == offsite.thread_id)
                    .expect("the same thread in Sent");
                assert_eq!(sent.member_ids, [1000, 1010]);
                assert_eq!(sent.count, 3);
            }
            other => panic!("expected conversations, got {other:?}"),
        }
        assert!(matches!(
            list_conversations_on(&d, "work", "drafts").expect("drafts"),
            MessageList::Drafts { .. }
        ));

        let thread = message_thread_on(&d, "work", 1007, "inbox").expect("thread");
        let members: Vec<(&str, i64)> = thread
            .messages
            .iter()
            .map(|m| (m.mailbox.as_str(), m.id))
            .collect();
        assert_eq!(
            members,
            [
                ("inbox", 1007),
                ("sent", 1010),
                ("sent", 1000),
                ("drafts", 0)
            ]
        );
        assert_eq!(thread.messages[3].draft_id.as_deref(), Some("offsite-note"));
        assert!(matches!(
            message_thread_on(&d, "work", 424242, "inbox"),
            Err(GuiError::NotFound { .. })
        ));
    }

    #[test]
    fn a_message_reads_as_text_and_as_meta() {
        let d = door();
        let text = message_text_on(&d, "work", 1001, None).expect("text");
        assert!(text.body.as_deref().unwrap_or_default().contains("ledger"));
        let meta = message_html_meta_on(&d, "work", 1001).expect("meta");
        assert_eq!(meta.html_url, "mpmsg://localhost/work/1001");
        assert_eq!(meta.attachments.len(), 1);
        assert!(meta.flags.contains(&"read".to_string()));
        assert!(matches!(
            message_text_on(&d, "work", 424242, None),
            Err(GuiError::NotFound { .. })
        ));
    }

    #[test]
    fn the_text_body_keeps_its_line_breaks_and_a_missing_one_is_none() {
        let (d, f) = fixture_door();
        let text = message_text_on(&d, "work", 1001, None).expect("text");
        assert_eq!((text.account.as_str(), text.row_id), ("work", 1001));
        let body = text.body.expect("a body");
        assert!(body.starts_with("Hi,\n\nthe quarterly ledger"), "{body:?}");
        assert!(f
            .calls()
            .iter()
            .any(|(m, p)| m == "message.get" && p["row_id"] == 1001 && p["body"] == true));
        f.clear_body("work", 1001);
        let none = message_text_on(&d, "work", 1001, None).expect("a row with no body");
        assert_eq!(none.body, None);
        assert_eq!(
            serde_json::to_value(&none).expect("json"),
            json!({"account": "work", "row_id": 1001, "body": null, "transient": false, "truncated": false})
        );
    }

    /// The text mode's first read asks for the head of the body alone (D4),
    /// and a read with no limit sends none.
    #[test]
    fn the_text_read_passes_its_body_limit_on() {
        let (d, f) = fixture_door();
        message_text_on(&d, "work", 1001, Some(65536)).expect("text");
        message_text_on(&d, "work", 1001, None).expect("text");
        let limits: Vec<Value> = f
            .calls()
            .iter()
            .filter(|(m, _)| m == "message.get")
            .map(|(_, p)| p["body_limit"].clone())
            .collect();
        assert_eq!(limits, [json!(65536), Value::Null]);
    }

    #[test]
    fn absent_headers_decode_as_none() {
        let meta = message_html_meta_on(&door(), "home", 1021).expect("meta");
        assert_eq!(meta.subject, None);
        assert_eq!(meta.date, None);
        assert_eq!(meta.cc, None);
        assert!(meta.from.is_some());
        let value = serde_json::to_value(&meta).expect("json");
        assert!(value["subject"].is_null() && value["date"].is_null());
        // The listing sends the same absent headers as `""`.
        match list_messages_on(&door(), "home", "newsletters").expect("list") {
            MessageList::Messages { rows, .. } => {
                let row = rows.iter().find(|r| r.id == 1021).expect("row 1021");
                assert_eq!((row.subject.as_str(), row.date_display.as_str()), ("", ""));
            }
            other => panic!("expected messages, got {other:?}"),
        }
    }

    #[test]
    fn a_null_header_on_the_wire_decodes() {
        let wire = json!({
            "selector": "mp://work/inbox/x", "account": "work", "mailbox": "inbox",
            "message_id": "<x@example>", "from": null, "to": null, "cc": null,
            "subject": null, "date": null, "flags": [], "invite": false, "attachments": []
        });
        let meta: MessageMeta = serde_json::from_value(wire).expect("decodes");
        assert_eq!((meta.from, meta.subject, meta.date), (None, None, None));
    }

    #[test]
    fn local_search_flattens_the_row_beside_the_mailbox() {
        let answer = search_local_on(
            &door(),
            &LocalSearchParams {
                account: "work".into(),
                query: "ledger".into(),
                ..Default::default()
            },
        )
        .expect("hits");
        assert_eq!(answer.order, SearchOrder::Newest, "the daemon's default");
        let hits = answer.hits;
        assert!(hits.len() >= 2);
        let value = serde_json::to_value(&hits[0]).expect("json");
        assert!(value["mailbox"].is_string());
        assert!(value["id"].is_i64());
        assert!(value.get("row").is_none());
    }

    /// The refusal the GUI showed truncated for `to:diyan` (PERSO-115): a
    /// `-32602` protocol error carrying the daemon's sentence, which the
    /// frontend reroutes to the server once `search_plan` says the store
    /// cannot answer the query.
    #[test]
    fn a_recipient_query_is_refused_by_the_local_search() {
        let error = search_local_on(
            &door(),
            &LocalSearchParams {
                account: "work".into(),
                query: "to:diyan".into(),
                ..Default::default()
            },
        )
        .expect_err("refused");
        assert_eq!(
            error,
            GuiError::Protocol {
                message: "message.search: the daemon refused the call: to: and cc: are not \
                          indexed by --local; drop --local to search them server-side (-32602)"
                    .into(),
                code: Some(-32602),
            }
        );
    }

    /// The form lowers as the TUI's `SearchForm::build_query` does: the
    /// structured fields are flags around the keywords, a blank form is no
    /// search, and a non-blank Advanced line takes over (PERSO-115).
    #[test]
    fn the_search_form_builds_the_query_the_tui_builds() {
        assert_eq!(search_plan(&SearchForm::default()), SearchPlan::Blank);
        assert_eq!(
            search_plan(&SearchForm {
                from: " ada ".into(),
                subject: "budget".into(),
                keywords: "q3 OR q4".into(),
                after: "2026-01-01".into(),
                attachment: true,
                ..Default::default()
            }),
            SearchPlan::Query {
                query: "from:\"ada\" subject:\"budget\" (\"q3\" OR \"q4\") after:\"2026-01-01\" has:attachment"
                    .into(),
                local: true,
                in_mailbox: None,
            }
        );
        assert_eq!(
            search_plan(&SearchForm {
                from: "ignored".into(),
                advanced: "subject:x in:Archive".into(),
                ..Default::default()
            }),
            SearchPlan::Query {
                query: "subject:\"x\" in:\"Archive\"".into(),
                local: true,
                in_mailbox: Some("Archive".into()),
            }
        );
    }

    /// `to:` is the server's alone: the store's index has no recipient
    /// column, which is why `message.search` refused the GUI's `to:diyan`
    /// (PERSO-115), and the plan says so before any call.
    #[test]
    fn a_recipient_term_is_not_one_the_store_can_answer() {
        for form in [
            SearchForm {
                keywords: "to:diyan".into(),
                ..Default::default()
            },
            SearchForm {
                to: "diyan".into(),
                ..Default::default()
            },
            SearchForm {
                advanced: "cc:x".into(),
                ..Default::default()
            },
        ] {
            let SearchPlan::Query { local, .. } = search_plan(&form) else {
                panic!("{form:?} should be a query");
            };
            assert!(!local, "{form:?}");
        }
    }

    #[test]
    fn a_bad_date_or_query_is_refused_in_the_parser_s_words() {
        let SearchPlan::Invalid { message } = search_plan(&SearchForm {
            before: "nope".into(),
            ..Default::default()
        }) else {
            panic!("a bad date should be refused");
        };
        assert!(message.contains("YYYY-MM-DD"), "{message}");
        let SearchPlan::Invalid { message } = search_plan(&SearchForm {
            advanced: "has:document".into(),
            ..Default::default()
        }) else {
            panic!("an unknown has: should be refused");
        };
        assert!(message.starts_with("invalid search query:"), "{message}");
    }

    /// The list header's `from: borrmann` (PERSO-115): the TUI's words,
    /// since both build the query through `mp_core`.
    #[test]
    fn a_field_with_a_space_before_its_value_is_the_tui_s_refusal() {
        let form = SearchForm {
            keywords: "from: borrmann".into(),
            ..Default::default()
        };
        let tui = mp_core::search::SearchFields {
            keywords: form.keywords.clone(),
            ..Default::default()
        }
        .build_query()
        .expect_err("refused");
        assert_eq!(search_plan(&form), SearchPlan::Invalid { message: tui });
        let SearchPlan::Invalid { message } = search_plan(&form) else {
            unreachable!()
        };
        assert_eq!(
            message,
            "invalid search query: from: needs a value\n  from: borrmann\n  ^"
        );
    }

    #[test]
    fn the_plan_serialises_with_a_kind_tag() {
        let value = serde_json::to_value(search_plan(&SearchForm {
            to: "diyan".into(),
            ..Default::default()
        }))
        .expect("json");
        assert_eq!(
            value,
            json!({"kind": "query", "query": "to:\"diyan\"", "local": false, "in_mailbox": null})
        );
        let form: SearchForm = serde_json::from_value(json!({"to": "diyan"})).expect("form");
        assert_eq!(form.to, "diyan");
    }

    /// A fixture door, the fixture, and its event stream.
    fn fixture_with_events() -> (
        Door,
        Arc<Fixture>,
        std::sync::mpsc::Receiver<mp_client::events::Incoming>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        (Door::Fixture(Arc::clone(&fixture)), fixture, rx)
    }

    /// The `(kind, payload)` of every event posted so far.
    fn drained(
        rx: &std::sync::mpsc::Receiver<mp_client::events::Incoming>,
    ) -> Vec<(String, Value)> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|i| match i {
                mp_client::events::Incoming::Event(e) => Some((e.kind, e.payload)),
                _ => None,
            })
            .collect()
    }

    fn parsed(path: &str) -> mp_core::types::EmailDraft {
        mp_core::draft::parse_email_draft(std::path::Path::new(path)).expect("the draft parses")
    }

    /// Open `path` with the fixture's stubbed editor, `zed --wait`.
    fn open_in_editor(f: &Fixture, path: &str) -> crate::editor::EditorLaunch {
        let env =
            |name: &str| (name == crate::editor::EDITOR_ENV).then(|| "zed --wait".to_string());
        let none = |_: &std::path::Path| false;
        let lookup = crate::editor::Lookup {
            env: &env,
            setting: None,
            is_file: &none,
            macos: true,
        };
        crate::editor::open_on(Some(f), &lookup, path, crate::editor::EXIT_WINDOW)
            .expect("journaled")
    }

    fn headers(to: &str, cc: &str, subject: &str) -> DraftHeaders {
        DraftHeaders {
            to: to.into(),
            cc: cc.into(),
            bcc: String::new(),
            subject: subject.into(),
        }
    }

    #[test]
    fn a_created_draft_is_a_file_with_frontmatter_and_a_taken_name_is_refused() {
        let (d, f, rx) = fixture_with_events();
        let created =
            draft_create_on(&d, "work", "note", None, false, None, None).expect("created");
        assert!(
            created.path.ends_with("/drafts/work/note.md"),
            "{}",
            created.path
        );
        assert_eq!(created.selector, format!("mp://work/drafts/{}", created.id));
        assert_eq!(created.source, None);
        let draft = parsed(&created.path);
        assert_eq!(draft.frontmatter.id.as_deref(), Some(created.id.as_str()));
        assert_eq!(draft.frontmatter.status.to_string(), "draft");
        assert!(
            draft.body_markdown.contains("Fixture GmbH"),
            "the account's default signature: {}",
            draft.body_markdown
        );
        let events = drained(&rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "draft.changed");
        assert_eq!(events[0].1["id"], created.id.as_str());

        match draft_create_on(&d, "work", "note", None, false, None, None) {
            Err(GuiError::Protocol {
                code: Some(-32602),
                message,
            }) => assert!(message.contains(&created.path), "{message}"),
            other => panic!("expected the collision, got {other:?}"),
        }
        assert!(matches!(
            draft_create_on(&d, "nobody", "x", None, false, None, None),
            Err(GuiError::NotFound {
                code: Some(-32005),
                ..
            })
        ));

        let wizard = headers("robin@example.com, ", "", " Hello ");
        let bare =
            draft_create_on(&d, "work", "bare", None, true, Some(&wizard), None).expect("bare");
        let draft = parsed(&bare.path);
        assert_eq!(draft.frontmatter.to.as_deref(), Some("robin@example.com"));
        assert_eq!(draft.frontmatter.subject, "Hello");
        assert!(
            !draft.body_markdown.contains("Fixture GmbH"),
            "no_signature"
        );
        let (_, params) = f.calls().last().cloned().expect("call");
        assert_eq!(
            params["headers"],
            json!({"to": "robin@example.com", "cc": "", "bcc": "", "subject": "Hello"}),
            "the daemon writes the headers, normalised"
        );
        assert!(params.get("body").is_none(), "an empty body is not sent");
        let short =
            draft_create_on(&d, "work", "short", Some("short"), false, None, None).expect("s");
        assert!(!parsed(&short.path).body_markdown.contains("Fixture GmbH"));
        let typed = draft_create_on(
            &d,
            "work",
            "typed",
            None,
            false,
            Some(&wizard),
            Some("Kurze Frage\n"),
        )
        .expect("typed");
        let (_, params) = f.calls().last().cloned().expect("call");
        assert_eq!(params["body"], "Kurze Frage\n");
        let body = parsed(&typed.path).body_markdown;
        let (text, signature) = (body.find("Kurze Frage"), body.find("Fixture GmbH"));
        assert!(text.is_some() && text < signature, "{body}");
        let blind = DraftHeaders {
            bcc: "chef@example.com".into(),
            ..headers("robin@example.com", "", "Blind")
        };
        let blind =
            draft_create_on(&d, "work", "blind", None, true, Some(&blind), None).expect("blind");
        match list_messages_on(&d, "work", "drafts").expect("drafts") {
            MessageList::Drafts { listing, .. } => {
                assert_eq!(listing.drafts.len(), 7);
                assert!(listing.drafts.iter().any(|r| r.id == bare.id && r.ready));
                let row = listing.drafts.iter().find(|r| r.id == blind.id);
                assert_eq!(
                    row.and_then(|r| r.bcc.as_deref()),
                    Some("chef@example.com"),
                    "the row carries the bcc `ce` fills its dialog from"
                );
            }
            other => panic!("expected drafts, got {other:?}"),
        }
    }

    #[test]
    fn a_reply_carries_in_reply_to_and_the_subject() {
        let (d, f) = fixture_door();
        let created = draft_reply_on(&d, "work", 1001, false, None, None, false).expect("reply");
        let (method, params) = f.calls().last().cloned().expect("call");
        assert_eq!(method, "draft.reply");
        assert_eq!(
            params,
            json!({"account": "work", "source": {"row_id": 1001}, "all": false})
        );
        let source = created.source.clone().expect("a reply names its source");
        assert_eq!(source.id, "inbox/1");
        assert_eq!(
            source.selector,
            "mp://work/inbox/quarterly-ledger-review-1001@fixture.example"
        );
        let draft = parsed(&created.path);
        assert!(draft
            .frontmatter
            .in_reply_to
            .as_deref()
            .is_some_and(|v| v.contains("quarterly-ledger-review-1001@fixture.example")));
        assert_eq!(draft.frontmatter.subject, "Re: Quarterly ledger review");
        assert_eq!(
            created.subject, draft.frontmatter.subject,
            "the answer names the subject"
        );
        assert_eq!(draft.frontmatter.to.as_deref(), Some("ivana@example.com"));
        assert!(draft.body_markdown.contains("quarterly ledger is attached"));
        assert!(
            draft.frontmatter.attachments.unwrap_or_default().is_empty(),
            "a reply carries no attachments"
        );

        let all = draft_reply_on(
            &d,
            "work",
            1001,
            true,
            Some(&headers("x@example.com", "y@example.com", "Custom")),
            None,
            false,
        )
        .expect("reply-all");
        let (_, params) = f.calls().last().cloned().expect("call");
        assert_eq!(params["all"], true);
        assert_eq!(
            params["headers"],
            json!({"to": "x@example.com", "cc": "y@example.com", "bcc": "", "subject": "Custom"})
        );
        let draft = parsed(&all.path);
        assert_eq!(
            (
                draft.frontmatter.to.as_deref(),
                draft.frontmatter.subject.as_str()
            ),
            (Some("x@example.com"), "Custom")
        );
        assert!(
            draft.frontmatter.in_reply_to.is_some(),
            "the override keeps the thread"
        );

        assert!(matches!(
            draft_reply_on(&d, "work", 424242, false, None, None, false),
            Err(GuiError::NotFound {
                code: Some(-32602),
                ..
            })
        ));
    }

    #[test]
    fn a_reply_and_a_forward_carry_the_signature_chosen_or_none() {
        let (d, f) = fixture_door();
        let reply =
            draft_reply_on(&d, "work", 1001, false, None, Some("short"), false).expect("reply");
        let (_, params) = f.calls().last().cloned().expect("call");
        assert_eq!(params["signature"], "short");
        assert!(!parsed(&reply.path).body_markdown.contains("Fixture GmbH"));

        let forward = draft_forward_on(
            &d,
            "work",
            &row(1001),
            false,
            Some(&headers("x@example.com", "", "Fwd: x")),
            None,
            true,
        )
        .expect("forward");
        let (method, params) = f.calls().last().cloned().expect("call");
        assert_eq!(method, "draft.forward");
        assert_eq!(params["no_signature"], true);
        assert!(params.get("signature").is_none());
        let body = parsed(&forward.path).body_markdown;
        assert!(!body.contains(mp_core::draft::SIG_START), "{body}");
    }

    fn row(row_id: i64) -> crate::attachments::MessageSource {
        crate::attachments::MessageSource::Row { row_id }
    }

    fn server_only() -> crate::attachments::MessageSource {
        crate::attachments::MessageSource::Hit {
            mailbox: "Archive".to_string(),
            message_id: "<server-only@fixture.example>".to_string(),
        }
    }

    /// The forward wizard over a server-only hit: `draft.forward` with the
    /// hit as its source and the wizard's headers, inline, as over a stored
    /// row, so both clients ask for a hit's recipients first (PERSO-155).
    #[test]
    fn a_server_only_hit_forwards_inline_with_the_wizards_headers() {
        let (d, f) = fixture_door();
        let created = draft_forward_on(
            &d,
            "work",
            &server_only(),
            false,
            Some(&headers("x@example.com", "", "Fwd: Server-only match")),
            None,
            false,
        )
        .expect("the inline forward of a server-only hit");
        let (method, params) = f.calls().last().cloned().expect("call");
        assert_eq!(method, "draft.forward");
        assert_eq!(
            params["source"],
            json!({"hit": {"message_id": "<server-only@fixture.example>", "mailbox": "Archive"}})
        );
        assert!(params.get("as_attachment").is_none(), "{params}");
        let draft = parsed(&created.path);
        assert_eq!(draft.frontmatter.to.as_deref(), Some("x@example.com"));
        assert_eq!(draft.frontmatter.subject, "Fwd: Server-only match");
        assert!(
            draft
                .body_markdown
                .contains("A message only the server holds."),
            "{}",
            draft.body_markdown
        );
    }

    #[test]
    fn a_forward_carries_the_attachments_and_a_hit_is_built_from_itself() {
        let (d, _f) = fixture_door();
        let forward =
            draft_forward_on(&d, "work", &row(1001), false, None, None, false).expect("forward");
        let draft = parsed(&forward.path);
        assert!(
            draft.body_markdown.contains("Fixture GmbH"),
            "no choice is the account's default signature"
        );
        assert!(draft.frontmatter.subject.starts_with("FW: "));
        assert!(draft.frontmatter.forwarded_from.is_some());
        let attachments = draft.frontmatter.attachments.unwrap_or_default();
        assert_eq!(attachments.len(), 1);
        assert!(attachments[0].ends_with("ledger-q3.pdf"));
        assert!(std::path::Path::new(&attachments[0]).is_file());

        let hit = DraftMessage {
            from: "Old Colleague <old@example.com>".into(),
            to: "me@example.com".into(),
            subject: "Old thread".into(),
            message_id: Some("<server-only@fixture.example>".into()),
            date_display: "Mon, 3 Mar 2025 09:00:00 +0100".into(),
            body_text: "A message only the server holds.\n".into(),
            ..Default::default()
        };
        let reply = draft_from_message_on(&d, "work", DraftKind::Reply, &hit).expect("reply");
        assert_eq!(reply.source, None);
        let draft = parsed(&reply.path);
        assert_eq!(draft.frontmatter.subject, "Re: Old thread");
        assert!(draft
            .frontmatter
            .in_reply_to
            .as_deref()
            .is_some_and(|v| v.contains("server-only@fixture.example")));
        let fwd = draft_from_message_on(&d, "work", DraftKind::Forward, &hit).expect("fwd");
        assert!(parsed(&fwd.path)
            .frontmatter
            .attachments
            .unwrap_or_default()
            .is_empty());
    }

    /// `cF` (PERSO-174): `draft.forward` with `as_attachment`, and the draft
    /// lists the message's `.eml` instead of its parts, over a body that
    /// quotes nothing: the account's signature alone, as Outlook writes it.
    #[test]
    fn a_forward_as_attachment_carries_the_eml_instead_of_the_parts() {
        let (d, f) = fixture_door();
        let forward = draft_forward_on(
            &d,
            "work",
            &row(1001),
            true,
            Some(&headers(
                "x@example.com",
                "",
                "Fwd: Quarterly ledger review",
            )),
            None,
            false,
        )
        .expect("forward");
        let (method, params) = f.calls().last().cloned().expect("call");
        assert_eq!(method, "draft.forward");
        assert_eq!(params["as_attachment"], true);
        let draft = parsed(&forward.path);
        assert_eq!(draft.frontmatter.to.as_deref(), Some("x@example.com"));
        let attachments = draft.frontmatter.attachments.unwrap_or_default();
        assert_eq!(attachments.len(), 1, "{attachments:?}");
        assert!(
            attachments[0].ends_with("2026-09-29_Quarterly ledger review.eml"),
            "{attachments:?}"
        );
        let eml = std::fs::read_to_string(&attachments[0]).expect("the .eml is on disk");
        assert!(
            eml.contains("Subject: Quarterly ledger review\r\n"),
            "{eml}"
        );
        assert!(
            !draft.body_markdown.contains(mp_core::draft::QUOTE_MARKER)
                && draft.body_markdown.contains("Fixture GmbH"),
            "the signature alone: {}",
            draft.body_markdown
        );
        assert!(!std::path::Path::new(&forward.path)
            .with_extension("html")
            .exists());

        let hit = draft_forward_on(&d, "work", &server_only(), true, None, None, false)
            .expect("the forward of a server-only hit");
        let (method, params) = f.calls().last().cloned().expect("call");
        assert_eq!(method, "draft.forward");
        assert_eq!(
            params,
            json!({
                "account": "work",
                "source": {"hit": {"message_id": "<server-only@fixture.example>", "mailbox": "Archive"}},
                "as_attachment": true,
            })
        );
        let draft = parsed(&hit.path);
        assert_eq!(
            draft.frontmatter.forwarded_from.as_deref(),
            Some("<server-only@fixture.example>")
        );
        let attachments = draft.frontmatter.attachments.unwrap_or_default();
        assert_eq!(attachments.len(), 1, "{attachments:?}");
        assert!(
            attachments[0].ends_with("2025-03-03_Server-only match.eml"),
            "{attachments:?}"
        );
        let nowhere = crate::attachments::MessageSource::Hit {
            mailbox: "Archive".to_string(),
            message_id: "<nowhere@example.com>".to_string(),
        };
        assert!(
            draft_forward_on(&d, "work", &nowhere, true, None, None, false).is_err(),
            "a hit the server does not have writes no draft"
        );

        let plain =
            draft_forward_on(&d, "work", &row(1001), false, None, None, false).expect("forward");
        let (_, params) = f.calls().last().cloned().expect("call");
        assert!(params.get("as_attachment").is_none(), "{params}");
        assert!(parsed(&plain.path)
            .frontmatter
            .attachments
            .unwrap_or_default()[0]
            .ends_with("ledger-q3.pdf"));
    }

    #[test]
    fn an_editor_save_publishes_draft_changed_and_leaves_the_row_in_place() {
        let (d, f, rx) = fixture_with_events();
        let offsite = draft_path_on(&d, "work", "offsite-note").expect("path");
        let launch = open_in_editor(&f, &offsite.path);
        assert_eq!(launch.pid, None, "the fixture spawns nothing");
        assert!(launch.fixture, "and says so");
        assert_eq!(launch.source, crate::editor::EditorSource::Env);
        assert_eq!(launch.editor, format!("zed --wait {}", offsite.path));
        let opens = f.editor_opens();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].path, offsite.path);
        assert_eq!(opens[0].command, ["zed", "--wait", offsite.path.as_str()]);
        assert!(drained(&rx).is_empty(), "opening publishes nothing");

        f.simulate("editor_save").expect("saved");
        let events = drained(&rx);
        assert_eq!(events.len(), 1);
        let (kind, payload) = &events[0];
        assert_eq!(kind, "draft.changed");
        assert_eq!(
            (&payload["account"], &payload["id"], &payload["path"]),
            (&json!("work"), &json!("offsite-note"), &json!(offsite.path))
        );
        let text = std::fs::read_to_string(&offsite.path).expect("file");
        assert!(text.trim_end().ends_with(crate::fixture::EDITOR_SAVE_LINE));
        // Drafts list newest created first, so an edit never moves one.
        match list_messages_on(&d, "work", "drafts").expect("drafts") {
            MessageList::Drafts { listing, .. } => {
                let ids: Vec<&str> = listing.drafts.iter().map(|r| r.id.as_str()).collect();
                assert_eq!(
                    ids,
                    ["angebot-antwort", "offsite-note"],
                    "the save left it where its creation time puts it"
                )
            }
            other => panic!("expected drafts, got {other:?}"),
        }
    }

    #[test]
    fn approve_refuses_an_invalid_draft_with_its_payload_and_goes_on() {
        let (d, f, rx) = fixture_with_events();
        let angebot = draft_path_on(&d, "work", "angebot-antwort").expect("path");
        open_in_editor(&f, &angebot.path);
        f.simulate("editor_invalid").expect("broken");
        let events = drained(&rx);
        assert_eq!(events[0].0, "draft.invalid");
        assert_eq!(events[0].1["id"], "angebot-antwort");

        let ids = ["angebot-antwort", "offsite-note", "missing"].map(String::from);
        let batch = draft_approve_on(&d, "work", &ids).expect("batch");
        assert_eq!(batch.done.len(), 1);
        assert_eq!(
            (batch.done[0].id.as_str(), batch.done[0].status.as_str()),
            ("offsite-note", "approved")
        );
        let offsite = parsed(&batch.done[0].path);
        assert_eq!(offsite.frontmatter.status.to_string(), "approved");
        assert_eq!(batch.failed.len(), 2);
        let refused = &batch.failed[0];
        assert_eq!(refused.id, "angebot-antwort");
        assert!(matches!(
            refused.error,
            GuiError::Protocol {
                code: Some(-32010),
                ..
            }
        ));
        let invalid = refused.invalid.as_ref().expect("the validation payload");
        assert_eq!(invalid.path, angebot.path);
        assert!(!invalid.diagnostics[0].message.is_empty());
        assert!(!invalid.diagnostics[0].message.contains("-32010"));
        assert_eq!(batch.failed[1].id, "missing");
        assert!(batch.failed[1].invalid.is_none());
        assert!(
            f.calls().iter().all(|(method, _)| method != "draft.list"),
            "the payload is the refusal's data, not a listing read"
        );
        let value = serde_json::to_value(&batch).expect("json");
        assert!(
            value["failed"][1].get("invalid").is_none(),
            "absent, not null"
        );

        let demoted = draft_demote_on(&d, "work", &["offsite-note".to_string()]).expect("d");
        assert_eq!(demoted.done[0].status, "draft");
        assert!(matches!(
            draft_approve_on(&d, "nobody", &ids),
            Err(GuiError::NotFound {
                code: Some(-32005),
                ..
            })
        ));
    }

    #[test]
    fn discard_refuses_a_draft_that_does_not_parse_and_leaves_its_file() {
        // The daemon resolves a discard's id against the drafts that parse,
        // so the stem a skipped file is listed under names nothing (-32602),
        // and the fixture answers the same.
        let (d, f, _rx) = fixture_with_events();
        let angebot = draft_path_on(&d, "work", "angebot-antwort").expect("path");
        open_in_editor(&f, &angebot.path);
        f.simulate("editor_invalid").expect("broken");
        let batch = draft_discard_on(&d, "work", &["angebot-antwort".to_string()]).expect("batch");
        assert!(batch.done.is_empty());
        assert_eq!(batch.failed[0].id, "angebot-antwort");
        assert!(
            matches!(
                batch.failed[0].error,
                GuiError::NotFound {
                    code: Some(-32602),
                    ..
                }
            ),
            "{:?}",
            batch.failed[0].error
        );
        assert!(std::path::Path::new(&angebot.path).exists());
        match list_messages_on(&d, "work", "drafts").expect("drafts") {
            MessageList::Drafts { listing, .. } => {
                assert!(listing.skipped.iter().any(|s| s.path == angebot.path))
            }
            other => panic!("expected drafts, got {other:?}"),
        }
    }

    #[test]
    fn set_recipients_rewrites_the_header_and_keeps_the_body() {
        let (d, _f, rx) = fixture_with_events();
        let angebot = draft_path_on(&d, "work", "angebot-antwort").expect("path");
        let body_of = |text: &str| text.splitn(3, "---\n").nth(2).map(str::to_string);
        let before = std::fs::read_to_string(&angebot.path).expect("file");
        let wizard = headers("a@example.com, b@example.com,", "c@example.com", "");
        let location =
            draft_set_recipients_on(&d, "work", "angebot-antwort", &wizard, true).expect("set");
        assert_eq!(location.path, angebot.path);
        let after = std::fs::read_to_string(&angebot.path).expect("file");
        assert_eq!(body_of(&after), body_of(&before), "the body is untouched");
        let draft = parsed(&angebot.path);
        assert_eq!(
            draft.frontmatter.to.as_deref(),
            Some("a@example.com, b@example.com")
        );
        assert_eq!(draft.frontmatter.cc.as_deref(), Some("c@example.com"));
        assert_eq!(
            draft.frontmatter.subject, "Re: Angebot Dachsanierung",
            "kept"
        );
        let events = drained(&rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "draft.changed");
        assert_eq!(events[0].1["to"], "a@example.com, b@example.com");

        draft_set_recipients_on(
            &d,
            "work",
            "angebot-antwort",
            &headers("a@example.com", "", "Neu"),
            false,
        )
        .expect("set");
        let draft = parsed(&angebot.path);
        assert_eq!(draft.frontmatter.subject, "Neu");
        assert_eq!(draft.frontmatter.cc, None);
        assert!(matches!(
            draft_set_recipients_on(&d, "work", "missing", &wizard, true),
            Err(GuiError::NotFound { .. })
        ));
    }

    /// The reader's preview asks for the whole body, past the CLI's 500-character cut (PERSO-101).
    #[test]
    fn the_draft_preview_carries_the_whole_body() {
        let (d, _f) = fixture_door();
        let path = draft_preview_on(&d, "work", "angebot-antwort")
            .expect("preview")
            .path;
        let mut text = std::fs::read_to_string(&path).expect("read the draft");
        text.push_str(&format!("{}THE END\n", "word ".repeat(200)));
        std::fs::write(&path, text).expect("lengthen the draft");
        let preview = draft_preview_on(&d, "work", "angebot-antwort").expect("preview");
        assert!(preview.body.chars().count() > 1000);
        assert!(preview.body.trim_end().ends_with("THE END"));
        assert!(!preview.body_truncated);
    }

    #[test]
    fn validate_preview_and_signatures_answer_from_the_files() {
        let (d, _f) = fixture_door();
        let offsite = draft_validate_on(&d, "work", "offsite-note").expect("validate");
        assert_eq!(offsite.reports.len(), 1);
        assert!(!offsite.reports[0].valid);
        assert!(offsite.reports[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("No recipients")));
        let preview = draft_preview_on(&d, "work", "angebot-antwort").expect("preview");
        assert_eq!(preview.to.as_deref(), Some("robin@example.com"));
        assert_eq!(preview.subject, "Re: Angebot Dachsanierung");
        assert!(preview.body.contains("Angebot") && preview.valid && !preview.body_truncated);
        assert!(matches!(
            draft_preview_on(&d, "work", "missing"),
            Err(GuiError::NotFound { .. })
        ));
        let signatures = signature_list_on(&d, "work").expect("signatures");
        assert_eq!(signatures.names, ["short", "work"]);
        assert_eq!(signatures.default.as_deref(), Some("work"));
        assert_eq!(signature_list_on(&d, "home").expect("home").default, None);
    }

    #[test]
    fn a_server_search_is_awaited_until_cancelled() {
        let d = door();
        let session = SessionHandle::new(true);
        let started = search_server_start_on(
            &session,
            &d,
            &ServerSearchParams {
                account: "work".into(),
                query: "ledger".into(),
                ..Default::default()
            },
        )
        .expect("started");
        assert_eq!(session.pending(), vec![started.operation_id.clone()]);
        assert_eq!(
            search_server_cancel_on(&session, &d, &started.operation_id).expect("cancel"),
            CancelOutcome::Cancelled
        );
        assert!(session.pending().is_empty());
        assert_eq!(
            search_server_cancel_on(&session, &d, &started.operation_id).expect("again"),
            CancelOutcome::AlreadySettled
        );
    }

    /// The send path's calls, in order, out of everything the fixture saw.
    fn send_calls(f: &Fixture) -> Vec<(String, Value)> {
        f.calls()
            .into_iter()
            .filter(|(m, _)| {
                matches!(
                    m.as_str(),
                    "draft.list"
                        | "draft.validate"
                        | "draft.approve"
                        | "send.draft"
                        | "send.approved"
                )
            })
            .collect()
    }

    #[test]
    fn send_draft_validates_approves_then_sends_with_the_hold() {
        let (d, f, rx) = fixture_with_events();
        let session = SessionHandle::new(true);
        let started =
            send_draft_on(&session, &d, "work", "angebot-antwort", true).expect("started");
        assert!(started.held);
        assert!(started.approved);
        let calls = send_calls(&f);
        let methods: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            methods,
            [
                "draft.list",
                "draft.validate",
                "draft.approve",
                "send.draft"
            ]
        );
        assert_eq!(
            calls[3].1,
            json!({"account": "work", "id": "angebot-antwort", "hold": true})
        );
        assert_eq!(session.pending(), vec![started.operation_id.clone()]);
        let kinds: Vec<String> = drained(&rx).into_iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, ["draft.changed", "send.hold_started"]);
        let value = serde_json::to_value(&started).expect("json");
        assert_eq!(
            value,
            json!({"operation_id": started.operation_id, "held": true, "approved": true})
        );
    }

    #[test]
    fn an_approved_draft_is_sent_without_a_second_approve() {
        let (d, f) = fixture_door();
        let session = SessionHandle::new(true);
        draft_approve_on(&d, "work", &["angebot-antwort".to_string()]).expect("approved");
        let before = send_calls(&f).len();
        let started =
            send_draft_on(&session, &d, "work", "angebot-antwort", false).expect("started");
        assert!(!started.held);
        assert!(!started.approved);
        let methods: Vec<String> = send_calls(&f)[before..]
            .iter()
            .map(|(m, _)| m.clone())
            .collect();
        assert_eq!(methods, ["draft.list", "draft.validate", "send.draft"]);
    }

    #[test]
    fn a_draft_that_does_not_validate_keeps_its_status_and_is_not_sent() {
        let (d, f) = fixture_door();
        let session = SessionHandle::new(true);
        let refused =
            send_draft_on(&session, &d, "work", "offsite-note", true).expect_err("refused");
        assert!(refused.invalid.is_none());
        assert!(matches!(
            refused.error,
            GuiError::Protocol { code: None, .. }
        ));
        assert!(
            refused.error.message().contains("does not validate"),
            "{refused:?}"
        );
        let methods: Vec<String> = send_calls(&f).into_iter().map(|(m, _)| m).collect();
        assert_eq!(methods, ["draft.list", "draft.validate"]);
        assert!(session.pending().is_empty());
    }

    #[test]
    fn a_refused_approve_stops_the_send_with_the_invalid_payload() {
        let (d, f, _rx) = fixture_with_events();
        let session = SessionHandle::new(true);
        let angebot = draft_path_on(&d, "work", "angebot-antwort").expect("path");
        open_in_editor(&f, &angebot.path);
        f.simulate("editor_invalid").expect("broken");
        let refused =
            send_draft_on(&session, &d, "work", "angebot-antwort", true).expect_err("refused");
        assert!(matches!(
            refused.error,
            GuiError::Protocol {
                code: Some(-32010),
                ..
            }
        ));
        let invalid = refused.invalid.as_ref().expect("the draft.invalid payload");
        assert_eq!(invalid.path, angebot.path);
        let methods: Vec<String> = send_calls(&f).into_iter().map(|(m, _)| m).collect();
        assert!(!methods.contains(&"send.draft".to_string()), "{methods:?}");
        assert!(session.pending().is_empty());
        // The refusal is a GuiError with `invalid` beside its fields.
        let value = serde_json::to_value(&refused).expect("json");
        assert_eq!(value["kind"], "protocol");
        assert_eq!(value["code"], -32010);
        assert_eq!(value["invalid"]["id"], "angebot-antwort");
        let missing = send_draft_on(&session, &d, "work", "missing", true).expect_err("missing");
        assert!(matches!(missing.error, GuiError::NotFound { .. }));
        let plain = serde_json::to_value(&missing).expect("json");
        assert!(plain.get("invalid").is_none(), "absent, not null");
    }

    #[test]
    fn send_approved_is_awaited_as_send_approved() {
        let (d, f) = fixture_door();
        let session = SessionHandle::new(true);
        let started = send_approved_on(&session, &d, "work", true).expect("started");
        assert!(!started.approved);
        assert_eq!(session.pending(), vec![started.operation_id.clone()]);
        assert_eq!(
            send_calls(&f).last().cloned().expect("call"),
            (
                "send.approved".to_string(),
                json!({"account": "work", "hold": true})
            )
        );
        assert!(matches!(
            send_approved_on(&session, &d, "nobody", true),
            Err(GuiError::NotFound { .. })
        ));
    }

    #[test]
    fn outbox_list_reads_the_listing_and_ever_used() {
        let (d, _f) = fixture_door();
        let home = outbox_list_on(&d, "home").expect("home");
        assert!(home.ever_used);
        assert_eq!(home.rows.len(), 1);
        assert_eq!(home.rows[0].state, "pending_send");
        assert!(home.rows[0].never_submitted);
        assert_eq!(home.counts.open, 1);
        let work = outbox_list_on(&d, "work").expect("work");
        assert!(!work.ever_used, "never queued is a fact, not an error");
        assert!(matches!(
            outbox_list_on(&d, "nobody"),
            Err(GuiError::NotFound { .. })
        ));
    }

    #[test]
    fn outbox_retry_is_awaited_as_outbox_retry_and_a_refusal_awaits_nothing() {
        let (d, f, rx) = fixture_with_events();
        f.set_send_delay(Duration::ZERO);
        f.simulate("send_fail").expect("armed");
        let session = SessionHandle::new(true);
        let sent = send_draft_on(&session, &d, "work", "angebot-antwort", false).expect("sent");
        session.forget_operation(&sent.operation_id);
        let failed = loop {
            let listing = outbox_list_on(&d, "work").expect("listing");
            if let Some(row) = listing.rows.into_iter().find(|r| r.state == "failed") {
                break row;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        drained(&rx);
        let started = outbox_retry_on(&session, &d, "work", failed.id).expect("started");
        assert_eq!(
            session.pending_kind(&started.operation_id),
            Some(PendingKind::OutboxRetry)
        );
        assert_eq!(
            f.calls().last().cloned().expect("call"),
            (
                "send.outbox_retry".to_string(),
                json!({"account": "work", "row_id": failed.id})
            )
        );
        let queued = outbox_list_on(&d, "home").expect("home").rows[0].id;
        let refused = outbox_retry_on(&session, &d, "home", queued).expect_err("refused");
        assert!(
            refused.message().contains("only a failed row"),
            "{refused:?}"
        );
        assert_eq!(session.pending(), vec![started.operation_id]);
        assert_eq!(
            serde_json::to_value(PendingKind::OutboxRetry).expect("json"),
            json!("outbox_retry")
        );
    }

    #[test]
    fn outbox_discard_answers_the_row_and_a_second_discard_is_not_found() {
        let (d, _f) = fixture_door();
        let row = outbox_list_on(&d, "home").expect("home").rows[0].clone();
        let discarded = outbox_discard_on(&d, "home", row.id).expect("discarded");
        assert!(discarded.discarded);
        assert_eq!(discarded.row_id, row.id);
        assert_eq!(discarded.message_id, row.message_id);
        assert!(outbox_list_on(&d, "home").expect("home").rows.is_empty());
        assert!(matches!(
            outbox_discard_on(&d, "home", row.id),
            Err(GuiError::NotFound {
                code: Some(-32602),
                ..
            })
        ));
    }
}
