//! The blocking door every client's reads and writes go through (P5-U4,
//! #0124), and the typed reads over it, lifted from `clients/tui` so a second
//! client shares both.
//!
//! [`Queries`] is an object-safe trait with one blocking `call`, implemented
//! for [`Session`](crate::session::Session) and
//! [`QueryHandle`](crate::session::QueryHandle), so a query layer is testable
//! over an in-process dispatcher without a socket. Its other methods have
//! default bodies: [`Queries::list_stream`] over `call`, which the two session
//! doors override with the streamed listing (#0138);
//! [`Queries::list_conversations`], which refuses, and which the two doors
//! override with the streamed conversation listing (#0142); and
//! [`Queries::thread_expanded`], `message.thread` as a conversation row's
//! expansion.
//!
//! Over it sit the reads a client needs, typed in the protocol's own
//! vocabulary ([`mp_protocol`]) rather than in any client's model: a listing
//! is `Vec<MessageListRow>`, the sidebar is `Vec<MailboxRow>`, a conversation
//! is a [`ThreadListing`], a calendar range is a [`CalendarViewResult`]. What a row
//! becomes on screen is each client's own mapping; the TUI's lives in
//! `mp_tui::queries` and `mp_tui::app::entry_from_row`.
//!
//! # Refusals
//!
//! A read here answers the daemon's refusal as an `Err` and decides nothing
//! about it. Whether a refused preview is an empty pane and a line in the log
//! (what the TUI does) or an error banner is presentation, so it is the
//! client's.
//!
//! # Leniency
//!
//! A listed row is decoded with [`MessageListRow`]'s own `serde` derive, one
//! row at a time, so a row a daemon older than the client produced still
//! decodes: every field but the identity defaults, and a client that refused a
//! whole list over one field it would have rendered as empty would turn an
//! additive protocol change into a list that will not paint.
//!
//! A streamed listing's chunk is the exception: the session thread decodes it
//! whole, straight from its bytes, into a `MessageRowsChunk` (PERSO-106), so a
//! row with no `id` or a field of the wrong type fails the stream as a
//! protocol error instead of becoming a blank row. The defaults still hold, so
//! a row an older daemon produced decodes there too.
//!
//! # Row deltas
//!
//! [`MessageRowDelta`] is the event half of the whole-list transfer
//! `docs/baselines/decisions/list-transfer.md` chose, in the two kinds the
//! daemon publishes: `state.remove` over `message:<account>/<mailbox>/<uid>`
//! drops a row, `state.invalidate` over `mailbox:<account>/<mailbox>` (outside
//! the counts scope) owes a refetch. The decision's `message.row` replace was
//! never published, and the protocol defines no such kind: a changed or new
//! row reaches a client as a `counts` invalidate of its mailbox.
//! [`apply_row_delta`] folds a delta into a held `Vec<MessageListRow>`, which
//! carries the uid a removal names, so this layer needs no uid index; a client
//! whose own row type drops the uid (the TUI's `EmailEntry`) keeps one of its
//! own.

use std::collections::HashMap;

use anyhow::Result;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::{json, Value};

use mp_protocol::attachment::{MessageAttachments, METHOD_MESSAGE_ATTACHMENTS};
use mp_protocol::calendar::{
    CalendarInfo, CalendarListResult, CalendarViewParams, CalendarViewResult, EventFrontmatter,
    EventProposedTime, EventRespondParams,
};
use mp_protocol::draft::{DraftListing, DraftLocation};
use mp_protocol::events::{KIND_INVALIDATE, KIND_REMOVE};
use mp_protocol::listing::{
    ConversationListing, MessageListRow, MessageListWindow, MessageListWindowParams,
    MessageListing, MessageWindowIds, MessageWindowIdsParams, SearchOrder, ThreadListing,
    METHOD_MESSAGE_LIST_CONVERSATIONS, METHOD_MESSAGE_LIST_WINDOW, METHOD_MESSAGE_WINDOW_IDS,
};
use mp_protocol::reminder::{
    CalendarReminder, CalendarRemindersParams, CalendarRemindersResult, ReminderSnoozed,
};
use mp_protocol::rendition::{MessageHtml, MessageHtmlParams, METHOD_MESSAGE_HTML};
use mp_protocol::state::MailboxRow;
use mp_protocol::EventEnvelope;

/// Something that answers a daemon method call and blocks for the answer.
///
/// One method, with exactly the signature
/// [`Session::call`](crate::session::Session::call) already had, so the
/// implementation for a session is a delegation and no second connect path
/// exists. Object safe on purpose: a client's typed reads take `&dyn Queries`
/// so a test can drive them over a dispatcher in the same process.
pub trait Queries {
    /// Call `method` with `params` and hand back its `result`.
    fn call(&self, method: &str, params: Value) -> Result<Value>;

    /// One whole mailbox of one account, newest first (#0138).
    ///
    /// [`Session`](crate::session::Session) and
    /// [`QueryHandle`](crate::session::QueryHandle) answer it through
    /// `message.list_stream`, collected on the session thread, so a mailbox
    /// past the response cap still lists. This default body is `message.list`
    /// with `limit: null` through [`Queries::call`], decoded into the same
    /// [`MessageListing`]: it is what keeps every implementor that answers
    /// only `call` (a test fixture, a fixture-mode door) listing exactly as it
    /// did, where a refusing default would break each of them.
    fn list_stream(&self, account: &str, mailbox: &str) -> Result<MessageListing> {
        let (method, params) = message_list_request(account, mailbox);
        Ok(decode_message_listing(
            account,
            mailbox,
            &self.call(method, params)?,
        ))
    }

    /// One mailbox of one account as conversations, newest first (#0142).
    ///
    /// [`Session`](crate::session::Session) and
    /// [`QueryHandle`](crate::session::QueryHandle) answer it through
    /// `message.list_conversations`, collected on the session thread. Unlike
    /// [`Queries::list_stream`], no non-streamed method answers it, so this
    /// default body refuses with an error naming the method: an implementor
    /// that answers only `call` serves a client that never asks for a
    /// conversation list, and one whose tests do overrides it.
    fn list_conversations(&self, account: &str, mailbox: &str) -> Result<ConversationListing> {
        Err(anyhow::anyhow!(
            "{METHOD_MESSAGE_LIST_CONVERSATIONS}: this door answers no streamed listing \
             (asked for {account}/{mailbox})"
        ))
    }

    /// The conversation of one listed row as its expansion under a
    /// conversation row: `message.thread` with `prefer_mailbox` set to the
    /// listed `mailbox` and `include_drafts` (#0142).
    ///
    /// Each copy of a message held twice is the one in `mailbox` when there is
    /// one, and the drafts that answer or forward a member join it as members
    /// whose `draft_id` is set.
    fn thread_expanded(&self, account: &str, row_id: i64, mailbox: &str) -> Result<ThreadListing> {
        let params = json!({
            "account": account,
            "row_id": row_id,
            "prefer_mailbox": mailbox,
            "include_drafts": true,
        });
        Ok(serde_json::from_value(
            self.call("message.thread", params)?,
        )?)
    }
}

impl Queries for crate::session::Session {
    fn call(&self, method: &str, params: Value) -> Result<Value> {
        crate::session::Session::call(self, method, params)
    }

    fn list_stream(&self, account: &str, mailbox: &str) -> Result<MessageListing> {
        crate::session::Session::list_stream(self, account, mailbox)
    }

    fn list_conversations(&self, account: &str, mailbox: &str) -> Result<ConversationListing> {
        crate::session::Session::list_conversations(self, account, mailbox)
    }
}

impl Queries for crate::session::QueryHandle {
    fn call(&self, method: &str, params: Value) -> Result<Value> {
        crate::session::QueryHandle::call(self, method, params)
    }

    fn list_stream(&self, account: &str, mailbox: &str) -> Result<MessageListing> {
        crate::session::QueryHandle::list_stream(self, account, mailbox)
    }

    fn list_conversations(&self, account: &str, mailbox: &str) -> Result<ConversationListing> {
        crate::session::QueryHandle::list_conversations(self, account, mailbox)
    }
}

// ---------------------------------------------------------------------------
// The mailbox listing
// ---------------------------------------------------------------------------

/// The `message.list` call for one whole mailbox, for a caller that dispatches
/// it itself (a background load posts the same request the blocking path
/// sends, rather than a second spelling of it).
///
/// `limit: null` is the whole list: there is no offset and no paging
/// parameter, because an offset is the option the list-transfer decision did
/// not choose and the row deltas keep the list current afterwards. It is one
/// frame, so it answers `frame_too_large` past about 34 000 rows; a caller
/// that can go through [`Queries::list_stream`] does (#0138).
pub fn message_list_request(account: &str, mailbox: &str) -> (&'static str, Value) {
    (
        "message.list",
        json!({"account": account, "mailbox": mailbox, "limit": null}),
    )
}

/// The `draft.list` call for one account's Drafts mailbox, every status.
///
/// A draft is a local file with no `messages` row, so the Drafts mailbox is
/// this method rather than `message.list`; which mailbox slug means "drafts"
/// is `mp_core::selector::DRAFTS_MAILBOX`, which this crate does not link.
pub fn draft_list_request(account: &str) -> (&'static str, Value) {
    ("draft.list", json!({"account": account, "status": null}))
}

/// One mailbox of one account, newest first, as the daemon's wire rows,
/// through [`Queries::list_stream`].
pub fn list_messages(q: &dyn Queries, account: &str, mailbox: &str) -> Result<Vec<MessageListRow>> {
    Ok(q.list_stream(account, mailbox)?.messages)
}

/// A window of one mailbox's rows around an anchor, through
/// `message.list_window`: lean rows, the mailbox's total and the window's
/// position. A row's selector is the answer's `selector_prefix` joined to the
/// row's `key`, and nothing else.
pub fn list_window(q: &dyn Queries, params: &MessageListWindowParams) -> Result<MessageListWindow> {
    let answer = q.call(METHOD_MESSAGE_LIST_WINDOW, serde_json::to_value(params)?)?;
    Ok(serde_json::from_value(answer)?)
}

/// The ids of every message of one mailbox its filter keeps, in list order,
/// through `message.window_ids`: what select all acts on. A daemon that
/// lacks the method does not list it in its handshake capabilities.
pub fn window_ids(q: &dyn Queries, params: &MessageWindowIdsParams) -> Result<MessageWindowIds> {
    let answer = q.call(METHOD_MESSAGE_WINDOW_IDS, serde_json::to_value(params)?)?;
    Ok(serde_json::from_value(answer)?)
}

/// One account's drafts, through `draft.list`.
pub fn list_drafts(q: &dyn Queries, account: &str) -> Result<DraftListing> {
    let (method, params) = draft_list_request(account);
    decode_draft_listing(&q.call(method, params)?)
}

/// The `messages` array of a `message.list` answer, each row decoded on its
/// own (see the module docs on leniency). An answer with no array is no rows.
pub fn decode_message_rows(answer: &Value) -> Vec<MessageListRow> {
    answer["messages"]
        .as_array()
        .map(|rows| rows.iter().map(row_from_wire).collect())
        .unwrap_or_default()
}

/// A whole `message.list` answer as a [`MessageListing`], as leniently as
/// [`decode_message_rows`] reads its rows: a missing `account` or `mailbox`
/// is the one that was asked for, and a missing `total` is the row count.
pub fn decode_message_listing(account: &str, mailbox: &str, answer: &Value) -> MessageListing {
    let messages = decode_message_rows(answer);
    MessageListing {
        account: answer["account"].as_str().unwrap_or(account).to_string(),
        mailbox: answer["mailbox"].as_str().unwrap_or(mailbox).to_string(),
        total: answer["total"].as_u64().unwrap_or(messages.len() as u64),
        messages,
    }
}

/// A `draft.list` answer.
pub fn decode_draft_listing(answer: &Value) -> Result<DraftListing> {
    Ok(<DraftListing as serde::Deserialize>::deserialize(answer)?)
}

/// One listed row as the typed wire row it is.
///
/// A row that does not decode at all (no `id`, or a field of the wrong type)
/// is logged and becomes [`MessageListRow::default`], which is what a list
/// that keeps painting needs: one blank row is visible, a list that will not
/// load is not.
pub fn row_from_wire(row: &Value) -> MessageListRow {
    // `&Value` is a `Deserializer`: no per-row clone of the whole object.
    <MessageListRow as serde::Deserialize>::deserialize(row).unwrap_or_else(|e| {
        log::warn!("[queries] a listed row did not decode: {e}");
        MessageListRow::default()
    })
}

// ---------------------------------------------------------------------------
// The local search pass
// ---------------------------------------------------------------------------

/// One `message.search` hit: the listing row, the mailbox it was found in, and
/// its body when the call asked for one (`body: true`).
///
/// The protocol documents a hit as "the same row plus the `mailbox`" and has
/// no struct for it, so this is the client's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchHit {
    /// The mailbox the hit lives in, which a listing row does not carry.
    pub mailbox: String,
    /// The envelope.
    pub row: MessageListRow,
    /// The stored plain-text body, `None` when the call did not ask for it.
    pub body: Option<String>,
}

/// The `hits` array of a `message.search` answer.
pub fn decode_search_hits(answer: &Value) -> Vec<SearchHit> {
    answer["hits"]
        .as_array()
        .map(|hits| {
            hits.iter()
                .map(|hit| SearchHit {
                    mailbox: hit["mailbox"].as_str().unwrap_or_default().to_string(),
                    row: row_from_wire(hit),
                    body: hit["body"].as_str().map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The order a `message.search` answer's hits are in, which a listing names:
/// the `order` the daemon echoes (PERSO-273).
///
/// A daemon from before PERSO-273 echoes none, because it ignores the
/// `order` param and ranks by bm25, so an answer without one is in
/// [`SearchOrder::Relevance`] whatever the call asked for.
pub fn decode_search_order(answer: &Value) -> SearchOrder {
    answer
        .get("order")
        .and_then(|order| serde_json::from_value(order.clone()).ok())
        .unwrap_or(SearchOrder::Relevance)
}

// ---------------------------------------------------------------------------
// The sidebar
// ---------------------------------------------------------------------------

/// The params `mailbox.list` takes.
pub fn mailbox_list_params(account: &str) -> Value {
    json!({"account": account})
}

/// One account's mailboxes with their counts, through `mailbox.list`.
pub fn mailbox_rows(q: &dyn Queries, account: &str) -> Result<Vec<MailboxRow>> {
    Ok(decode_mailbox_rows(
        &q.call("mailbox.list", mailbox_list_params(account))?,
    ))
}

/// The `mailboxes` array of a `mailbox.list` answer. A row that does not
/// decode is logged and skipped, so one malformed row costs its own count and
/// not the sidebar's.
pub fn decode_mailbox_rows(answer: &Value) -> Vec<MailboxRow> {
    answer["mailboxes"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    <MailboxRow as serde::Deserialize>::deserialize(row)
                        .map_err(|e| log::warn!("[queries] a mailbox row did not decode: {e}"))
                        .ok()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `slug -> total` over a `mailbox.list` answer, the shape a sidebar that
/// already knows its own mailbox order looks counts up in.
pub fn totals_by_slug(rows: &[MailboxRow]) -> HashMap<&str, u64> {
    rows.iter()
        .map(|row| (row.slug.as_str(), row.total))
        .collect()
}

// ---------------------------------------------------------------------------
// One message
// ---------------------------------------------------------------------------

/// The text a reader shows for one row, through `message.get`.
///
/// Addressed by `row_id`, the `id` the listing carried, so a client holding a
/// listed row needs no second identity for it. `None` when the row has no
/// text body ([`MessagePreview::reading_text`]).
pub fn message_body(q: &dyn Queries, account: &str, row_id: i64) -> Result<Option<String>> {
    Ok(message_preview(q, account, row_id)?.reading_text())
}

/// What a preview of one row reads off its `message.get` record: the body,
/// and the recipients a `message.thread` row does not carry, which a
/// conversation member's headers need (PERSO-146).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessagePreview {
    pub body: Option<String>,
    /// The daemon's sentence for a body the store had lost and could not get
    /// back from the server (PERSO-205), present only with a `None` body.
    pub body_unavailable: Option<String>,
    /// The daemon's sentence for a body the store had lost and the server is
    /// sending again (PERSO-205), present only with a `None` body: a reader
    /// shows it until `message.body_fetched` names the row, then reads again.
    pub body_pending: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    /// Whether `body` is the head of a longer body, cut at the `body_limit`
    /// the read asked for.
    pub truncated: bool,
    /// The note on the message, when the read asked for it (`note: true`)
    /// and the daemon answered it: `Some(None)` for a message with no note,
    /// `None` when the answer carries no `note` key, from a daemon older than
    /// the key or one that could not read its notes, which a reader then
    /// asks `note.get` for (D4).
    pub note: Option<Option<mp_protocol::note::Note>>,
    /// The label of the note's preset, when the live configuration names it.
    pub note_label: Option<String>,
}

impl MessagePreview {
    /// The `message.get` params of one row's preview read: the whole body
    /// when `body_limit` is `None`, else at most that many bytes of it, and
    /// the note on the row with it when `note` is set.
    pub fn params(account: &str, row_id: i64, body_limit: Option<usize>, note: bool) -> Value {
        let mut params = json!({"account": account, "row_id": row_id, "body": true});
        if let Some(limit) = body_limit {
            params["body_limit"] = json!(limit);
        }
        if note {
            params["note"] = json!(true);
        }
        params
    }

    /// What a preview reads off a `message.get` answer.
    pub fn from_answer(answer: &Value) -> Self {
        let text = |key: &str| answer[key].as_str().map(str::to_string);
        MessagePreview {
            body: text("body"),
            body_unavailable: text("body_unavailable"),
            body_pending: text("body_pending"),
            to: text("to"),
            cc: text("cc"),
            truncated: answer["body_truncated"].as_bool().unwrap_or(false),
            note: answer
                .get("note")
                .and_then(|note| serde_json::from_value(note.clone()).ok()),
            note_label: text("note_label"),
        }
    }

    /// What a reader shows where the body goes: the body, or the daemon's
    /// sentence for one it could not get back or is still fetching, in
    /// parentheses so it does not read as the sender's text; `None` for a
    /// message with no text body.
    pub fn reading_text(&self) -> Option<String> {
        self.body.clone().or_else(|| {
            self.body_unavailable
                .as_deref()
                .or(self.body_pending.as_deref())
                .map(|why| format!("({why})"))
        })
    }

    /// Whether what [`Self::reading_text`] shows is the daemon's word on a
    /// body it does not have (still fetching it, or could not get it back)
    /// rather than the message's own text: a reader shows it and keeps no
    /// copy, so the next read asks again.
    pub fn is_transient(&self) -> bool {
        self.body.is_none() && (self.body_unavailable.is_some() || self.body_pending.is_some())
    }
}

/// One row's body and recipients through the one `message.get` that
/// [`message_body`] sends.
pub fn message_preview(q: &dyn Queries, account: &str, row_id: i64) -> Result<MessagePreview> {
    message_preview_within(q, account, row_id, None)
}

/// [`message_preview`] with the body cut at `body_limit` bytes when one is
/// given, [`MessagePreview::truncated`] saying whether it was: what a
/// reader shows before it asks for the rest.
pub fn message_preview_within(
    q: &dyn Queries,
    account: &str,
    row_id: i64,
    body_limit: Option<usize>,
) -> Result<MessagePreview> {
    let answer = q.call(
        "message.get",
        MessagePreview::params(account, row_id, body_limit, false),
    )?;
    Ok(MessagePreview::from_answer(&answer))
}

/// The browser rendition of one row, inline, through `message.html`: the same
/// bytes `message.materialise_html` writes to a file, with no handle to
/// release.
///
/// A rendition over [`mp_protocol::rendition::MAX_INLINE_HTML_BYTES`] is a
/// `frame_too_large` refusal whose `data` is an
/// [`InlineHtmlRefusal`](mp_protocol::rendition::InlineHtmlRefusal) naming
/// `message.materialise_html`, and a row with no markup is `-32602`; both come
/// back as the `Err` they are, for the client to fall back or say so.
pub fn message_html(q: &dyn Queries, account: &str, row_id: i64) -> Result<MessageHtml> {
    let params = MessageHtmlParams {
        account: account.to_string(),
        row_id: Some(row_id),
        ..MessageHtmlParams::default()
    };
    let answer = q.call(METHOD_MESSAGE_HTML, serde_json::to_value(params)?)?;
    Ok(serde_json::from_value(answer)?)
}

/// One message's parts, through `message.attachments` (PERSO-222): in reading
/// order, the real attachments and then the inline images, each with the
/// `part` `message.materialise_attachment` takes.
///
/// `address` is the call's whole params, `account` and one of the addresses
/// `message.get` takes (`row_id`, `id`, `selector` with an optional
/// `mailbox`, or a server-search hit's `hit`), because a client holds one
/// address form or another and the daemon resolves them all alike.
pub fn message_attachments(q: &dyn Queries, address: Value) -> Result<MessageAttachments> {
    Ok(serde_json::from_value(
        q.call(METHOD_MESSAGE_ATTACHMENTS, address)?,
    )?)
}

/// The conversation one message belongs to, through `message.thread`
/// (`LST-10`): oldest first, deduped by `Message-ID`, with the addressed
/// message marked `current`.
pub fn thread(q: &dyn Queries, account: &str, row_id: i64) -> Result<ThreadListing> {
    let params = json!({"account": account, "row_id": row_id});
    Ok(serde_json::from_value(q.call("message.thread", params)?)?)
}

/// One message's invitation card, through `message.invite`.
///
/// `None` when the row carries no iMIP payload or the payload does not parse.
pub fn message_invite(
    q: &dyn Queries,
    account: &str,
    row_id: i64,
) -> Result<Option<EventFrontmatter>> {
    Ok(message_invite_card(q, account, row_id)?.map(|card| card.event))
}

/// One message's invitation card and the server event it stands for, through
/// `message.invite`.
#[derive(Debug, Clone, PartialEq)]
pub struct InviteCard {
    /// The folded card.
    pub event: EventFrontmatter,
    /// The server event the invitation names on an account with a calendar
    /// backend (PERSO-200), `None` when the server names none or the account
    /// has no backend.
    pub event_id: Option<String>,
}

/// [`message_invite`] with the `event_id` the daemon names beside the card,
/// which is what an answer goes to: the server event when there is one, else
/// the invitation mail's own `imip:<row_id>`.
pub fn message_invite_card(
    q: &dyn Queries,
    account: &str,
    row_id: i64,
) -> Result<Option<InviteCard>> {
    let params = json!({"account": account, "row_id": row_id});
    let answer = q.call("message.invite", params)?;
    match answer.get("event") {
        None | Some(Value::Null) => Ok(None),
        Some(event) => Ok(Some(InviteCard {
            event: serde_json::from_value(event.clone())?,
            event_id: answer
                .get("event_id")
                .and_then(Value::as_str)
                .map(str::to_string),
        })),
    }
}

/// One message's raw `invite.ics` bytes, through `message.ics`, decoded from
/// the base64 the wire carries them in (a blob is bytes, a JSON string is
/// not). `None` when the row has no ics.
pub fn message_ics(q: &dyn Queries, account: &str, row_id: i64) -> Result<Option<Vec<u8>>> {
    let params = json!({"account": account, "row_id": row_id});
    let answer = q.call("message.ics", params)?;
    let Some(encoded) = answer.get("ics").and_then(Value::as_str) else {
        return Ok(None);
    };
    Ok(Some(BASE64.decode(encoded)?))
}

/// Where one draft's file is, through `draft.path`.
///
/// The daemon answers where the file is and not what is in it: a draft is a
/// local Markdown file whose format is `mp_core::draft`'s, and a client parses
/// it with that parser (`mp_tui::queries::draft_body` does).
pub fn draft_path(q: &dyn Queries, account: &str, id: &str) -> Result<DraftLocation> {
    let params = json!({"account": account, "id": id});
    Ok(serde_json::from_value(q.call("draft.path", params)?)?)
}

// ---------------------------------------------------------------------------
// The server calendar (PERSO-200)
// ---------------------------------------------------------------------------

/// The calendars of every account, or of `account`, through
/// `calendar.list`: the server calendars of an account with a backend, and
/// the virtual `imip` calendar of an account with invitation mails.
pub fn calendar_list(q: &dyn Queries, account: Option<&str>) -> Result<Vec<CalendarInfo>> {
    let params = match account {
        Some(account) => json!({"account": account}),
        None => json!({}),
    };
    let answer: CalendarListResult = serde_json::from_value(q.call("calendar.list", params)?)?;
    Ok(answer.calendars)
}

/// Show or hide one calendar, through `calendar.set_visibility`.
pub fn calendar_set_visibility(
    q: &dyn Queries,
    account: &str,
    calendar: &str,
    visible: bool,
) -> Result<()> {
    let params = json!({"account": account, "calendar": calendar, "visible": visible});
    q.call("calendar.set_visibility", params)?;
    Ok(())
}

/// The events in a range, merged across accounts and sorted by start, through
/// `calendar.view`.
pub fn calendar_view(q: &dyn Queries, params: &CalendarViewParams) -> Result<CalendarViewResult> {
    let answer = q.call("calendar.view", serde_json::to_value(params)?)?;
    Ok(serde_json::from_value(answer)?)
}

/// One event, or a series master, with the series of an occurrence, through
/// `event.get`.
pub fn event_get(
    q: &dyn Queries,
    account: &str,
    event: &str,
) -> Result<mp_protocol::calendar::EventGetResult> {
    let answer = q.call("event.get", json!({"account": account, "event": event}))?;
    Ok(serde_json::from_value(answer)?)
}

/// The `params` of `event.respond`, an operation a client starts through its
/// own operation path and watches to its `EventRespondResult`; `proposed`
/// is the new time a tentative or a decline proposes.
pub fn event_respond_params(
    account: &str,
    event: &str,
    response: &str,
    comment: Option<&str>,
    send_response: bool,
    proposed: Option<&EventProposedTime>,
) -> Value {
    serde_json::to_value(EventRespondParams {
        account: account.to_string(),
        event: event.to_string(),
        response: response.to_string(),
        comment: comment.map(str::to_string),
        send_response: Some(send_response),
        proposed_time: proposed.cloned(),
    })
    .unwrap_or_else(|_| json!({"account": account, "event": event, "response": response}))
}

// ---------------------------------------------------------------------------
// The calendar reminders (PERSO-255)
// ---------------------------------------------------------------------------

/// The fired reminders waiting for the user, of every account or of
/// `accounts`, through `calendar.reminders`.
pub fn calendar_reminders(
    q: &dyn Queries,
    accounts: Option<&[String]>,
) -> Result<Vec<CalendarReminder>> {
    let params = CalendarRemindersParams {
        accounts: accounts.map(<[String]>::to_vec),
    };
    let answer: CalendarRemindersResult =
        serde_json::from_value(q.call("calendar.reminders", serde_json::to_value(params)?)?)?;
    Ok(answer.reminders)
}

/// Dismiss the reminder of `event`, through `calendar.dismiss_reminder`.
pub fn calendar_dismiss_reminder(q: &dyn Queries, account: &str, event: &str) -> Result<()> {
    q.call(
        "calendar.dismiss_reminder",
        json!({"account": account, "event": event}),
    )?;
    Ok(())
}

/// Snooze the reminder of `event` for `minutes`, through
/// `calendar.snooze_reminder`; answers when it fires again.
pub fn calendar_snooze_reminder(
    q: &dyn Queries,
    account: &str,
    event: &str,
    minutes: u32,
) -> Result<ReminderSnoozed> {
    let answer = q.call(
        "calendar.snooze_reminder",
        json!({"account": account, "event": event, "minutes": minutes}),
    )?;
    Ok(serde_json::from_value(answer)?)
}

// ---------------------------------------------------------------------------
// Row deltas
// ---------------------------------------------------------------------------

/// One change to a held mailbox list, decoded from one event. See the module
/// docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageRowDelta {
    /// One row is gone, named the way the daemon names it.
    Remove {
        /// The account it belonged to.
        account: String,
        /// The mailbox it belonged to.
        mailbox: String,
        /// Its uid within the mailbox.
        uid: i64,
    },
    /// A whole listing went stale and owes a `message.list`.
    Invalidate {
        /// The account whose listing it is.
        account: String,
        /// The mailbox whose listing it is.
        mailbox: String,
    },
}

impl MessageRowDelta {
    /// Decode one event, or `None` for an event that is not about a row.
    ///
    /// An unrelated kind is not a delta and may not become one: letting a sync
    /// tick or a draft change decode into something applicable would let it
    /// silently rewrite a message list. The counts scope of an invalidate is
    /// the sidebar's, not the list's, so it is not a delta either: a hundred
    /// count changes for one mailbox must not each refetch the open list.
    pub fn decode(event: &EventEnvelope) -> Option<MessageRowDelta> {
        match event.kind.as_str() {
            KIND_REMOVE => {
                let (account, mailbox, uid) =
                    message_resource(event.payload["resource"].as_str()?)?;
                Some(MessageRowDelta::Remove {
                    account,
                    mailbox,
                    uid,
                })
            }
            KIND_INVALIDATE => {
                if event.payload["scope"]["query"].as_str() == Some("counts") {
                    return None;
                }
                let (account, mailbox) = mailbox_resource(event.payload["resource"].as_str()?)?;
                Some(MessageRowDelta::Invalidate { account, mailbox })
            }
            _ => None,
        }
    }

    /// The account this delta is about.
    pub fn account(&self) -> &str {
        match self {
            MessageRowDelta::Remove { account, .. }
            | MessageRowDelta::Invalidate { account, .. } => account,
        }
    }

    /// The mailbox this delta is about.
    pub fn mailbox(&self) -> &str {
        match self {
            MessageRowDelta::Remove { mailbox, .. }
            | MessageRowDelta::Invalidate { mailbox, .. } => mailbox,
        }
    }
}

/// Fold one delta into a held list of `mailbox`, answering whether nothing is
/// owed.
///
/// `true` means the list is current again, `false` means the caller must
/// re-issue `message.list`. A delta about another mailbox folds as a no-op and
/// answers `true`: the other mailboxes move constantly, and refetching the
/// open list on each of them would put back exactly the per-event whole-list
/// transfer the deltas exist to avoid.
///
/// A removal drops the row with that uid.
pub fn apply_row_delta(
    held: &mut Vec<MessageListRow>,
    mailbox: &str,
    delta: &MessageRowDelta,
) -> bool {
    if delta.mailbox() != mailbox {
        return true;
    }
    match delta {
        MessageRowDelta::Remove { uid, .. } => {
            held.retain(|row| row.uid != *uid);
            true
        }
        MessageRowDelta::Invalidate { .. } => false,
    }
}

/// The `(account, mailbox, uid)` of a `message:<account>/<mailbox>/<uid>`
/// resource, or `None` for a resource about anything else. The mailbox may
/// itself contain `/` (a server folder path); the uid is the last segment.
pub fn message_resource(resource: &str) -> Option<(String, String, i64)> {
    let path = resource.strip_prefix("message:")?;
    let (account, rest) = path.split_once('/')?;
    let (mailbox, uid) = rest.rsplit_once('/')?;
    Some((account.to_string(), mailbox.to_string(), uid.parse().ok()?))
}

/// The `(account, mailbox)` of a `mailbox:<account>/<mailbox>` resource.
pub fn mailbox_resource(resource: &str) -> Option<(String, String)> {
    let (account, mailbox) = resource.strip_prefix("mailbox:")?.split_once('/')?;
    Some((account.to_string(), mailbox.to_string()))
}

/// The account of a `draft:<account>/<id>` (or `draft:<account>`) resource.
pub fn draft_resource_account(resource: &str) -> Option<&str> {
    resource.strip_prefix("draft:")?.split('/').next()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// The `result` of a committed response fixture.
    fn fixture_result(raw: &str) -> Value {
        serde_json::from_str::<Value>(raw).expect("fixture is JSON")["result"].clone()
    }

    /// The `params` of a committed notification fixture, as an envelope.
    fn fixture_event(raw: &str) -> EventEnvelope {
        let value: Value = serde_json::from_str(raw).expect("fixture is JSON");
        serde_json::from_value(value["params"].clone()).expect("an event envelope")
    }

    /// A [`Queries`] that answers one canned result and records the call.
    struct Canned {
        answer: Value,
        seen: RefCell<Vec<(String, Value)>>,
    }

    impl Canned {
        fn new(answer: Value) -> Self {
            Canned {
                answer,
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl Queries for Canned {
        fn call(&self, method: &str, params: Value) -> Result<Value> {
            self.seen.borrow_mut().push((method.to_string(), params));
            Ok(self.answer.clone())
        }
    }

    #[test]
    fn the_message_list_fixture_decodes_into_typed_rows() {
        let answer = fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.list.response.json"
        ));
        let rows = decode_message_rows(&answer);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, 3141);
        assert_eq!(rows[0].uid, 1846);
        assert_eq!(rows[0].cc.as_deref(), Some("team@example.com"));
        assert!(rows[0].flags.answered && rows[0].flags.seen);
        assert!(rows[1].flags.flagged && rows[1].has_attachments);
        assert_eq!(
            rows[1].selector,
            "mp://work/inbox/Invoice-2025-114@example.com"
        );
    }

    /// A capped preview read sends its `body_limit` and reads the cut back
    /// (D4); the uncapped one sends none.
    #[test]
    fn a_capped_preview_read_sends_its_body_limit() {
        let door = Canned::new(serde_json::json!({
            "body": "head", "body_truncated": true,
        }));
        let preview = message_preview_within(&door, "work", 7, Some(4)).expect("a preview");
        assert!(preview.truncated);
        message_preview(&door, "work", 7).expect("a preview");
        let seen = door.seen.borrow();
        assert_eq!(seen[0].0, "message.get");
        assert_eq!(seen[0].1["body_limit"], 4);
        assert!(seen[1].1.get("body_limit").is_none_or(Value::is_null));
    }

    /// The window call asks with the committed request and decodes the
    /// committed answer, whose keys join into selectors.
    #[test]
    fn list_window_asks_and_decodes_the_committed_fixtures() {
        let request: Value = serde_json::from_str(include_str!(
            "../../mp-protocol/fixtures/message.list_window.request.json"
        ))
        .unwrap();
        let params: MessageListWindowParams =
            serde_json::from_value(request["params"].clone()).unwrap();
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.list_window.response.json"
        )));
        let window = list_window(&door, &params).expect("a window");
        assert_eq!(
            door.seen.borrow()[0],
            (
                METHOD_MESSAGE_LIST_WINDOW.to_string(),
                request["params"].clone()
            )
        );
        assert_eq!(window.rows[0].id, 3141);
        assert_eq!(
            format!("{}{}", window.selector_prefix, window.rows[0].key),
            "mp://work/inbox/Bericht@example.com"
        );
        assert_eq!(window.filtered_total, None);
    }

    /// A filtered window asks with its filter and decodes `filtered_total`
    /// beside the mailbox's total.
    #[test]
    fn window_filter_list_window_asks_and_decodes_the_filtered_fixtures() {
        let request: Value = serde_json::from_str(include_str!(
            "../../mp-protocol/fixtures/message.list_window.filtered.request.json"
        ))
        .unwrap();
        let params: MessageListWindowParams =
            serde_json::from_value(request["params"].clone()).unwrap();
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.list_window.filtered.response.json"
        )));
        let window = list_window(&door, &params).expect("a window");
        assert_eq!(door.seen.borrow()[0].1, request["params"]);
        assert_eq!(window.filtered_total, Some(2));
        assert_eq!(window.total, 50_000);
    }

    /// The ids call asks with the committed request and decodes the ids in
    /// list order.
    #[test]
    fn window_filter_window_ids_asks_and_decodes_the_committed_fixtures() {
        let request: Value = serde_json::from_str(include_str!(
            "../../mp-protocol/fixtures/message.window_ids.request.json"
        ))
        .unwrap();
        let params: MessageWindowIdsParams =
            serde_json::from_value(request["params"].clone()).unwrap();
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.window_ids.response.json"
        )));
        let ids = window_ids(&door, &params).expect("the ids");
        assert_eq!(
            door.seen.borrow()[0],
            (
                METHOD_MESSAGE_WINDOW_IDS.to_string(),
                request["params"].clone()
            )
        );
        assert_eq!(ids.ids, vec![3141, 3140, 2718]);
        assert_eq!(ids.total, 50_000);
    }

    /// The server-calendar reads ask with the committed request shapes and
    /// decode the committed answers.
    #[test]
    fn the_calendar_reads_decode_the_committed_answers() {
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/calendar.list.response.json"
        )));
        let calendars = calendar_list(&door, None).expect("calendars");
        assert_eq!(calendars.len(), 3);
        assert_eq!(door.seen.borrow()[0], ("calendar.list".into(), json!({})));

        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/calendar.view.response.json"
        )));
        let request: Value = serde_json::from_str(include_str!(
            "../../mp-protocol/fixtures/calendar.view.request.json"
        ))
        .unwrap();
        let params: CalendarViewParams = serde_json::from_value(request["params"].clone()).unwrap();
        let view = calendar_view(&door, &params).expect("a view");
        assert_eq!(view.events.len(), 2);
        assert_eq!(door.seen.borrow()[0].1, request["params"]);

        let request: Value = serde_json::from_str(include_str!(
            "../../mp-protocol/fixtures/event.respond.request.json"
        ))
        .unwrap();
        let proposed = EventProposedTime {
            start: "2026-11-18T15:00".into(),
            end: Some("2026-11-18T16:00".into()),
            duration: None,
            zone: Some("Europe/Berlin".into()),
        };
        assert_eq!(
            event_respond_params(
                "evoqs",
                "AAMkADev1",
                "tentative",
                Some("I may be late"),
                true,
                Some(&proposed),
            ),
            request["params"]
        );
    }

    /// The reminder calls ask with the committed request shapes and decode
    /// the committed answers.
    #[test]
    fn the_reminder_calls_match_the_committed_fixtures() {
        let request = |raw: &str| -> Value {
            serde_json::from_str::<Value>(raw).expect("fixture is JSON")["params"].clone()
        };
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/calendar.reminders.response.json"
        )));
        let accounts = ["evoqs".to_string()];
        let reminders = calendar_reminders(&door, Some(&accounts)).expect("reminders");
        assert_eq!(reminders[0].event, "AAMkADev2");
        assert_eq!(
            door.seen.borrow()[0].1,
            request(include_str!(
                "../../mp-protocol/fixtures/calendar.reminders.request.json"
            ))
        );

        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/calendar.dismiss_reminder.response.json"
        )));
        calendar_dismiss_reminder(&door, "evoqs", "AAMkADev2").expect("dismissed");
        assert_eq!(
            door.seen.borrow()[0].1,
            request(include_str!(
                "../../mp-protocol/fixtures/calendar.dismiss_reminder.request.json"
            ))
        );

        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/calendar.snooze_reminder.response.json"
        )));
        let snoozed = calendar_snooze_reminder(&door, "evoqs", "AAMkADev2", 5).expect("snoozed");
        assert_eq!(snoozed.until, "2026-07-09T06:50:00Z");
        assert_eq!(
            door.seen.borrow()[0].1,
            request(include_str!(
                "../../mp-protocol/fixtures/calendar.snooze_reminder.request.json"
            ))
        );
    }

    /// `message_html` addresses the row by `row_id` alone and decodes the
    /// committed answer.
    #[test]
    fn message_html_asks_by_row_id_and_decodes_the_rendition() {
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.html.response.json"
        )));
        let answer = message_html(&door, "work", 3141).expect("a rendition");
        assert_eq!(answer.row_id, 3141);
        assert_eq!(answer.bytes, answer.html.len() as u64);
        let seen = door.seen.borrow();
        assert_eq!(seen[0].0, "message.html");
        assert_eq!(seen[0].1, json!({"account": "work", "row_id": 3141}));
    }

    /// `message_attachments` sends the address it is given and decodes the
    /// committed listing, whose order and indexes it keeps as the daemon
    /// sent them.
    #[test]
    fn message_attachments_sends_the_address_and_keeps_the_daemons_order() {
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.attachments.response.json"
        )));
        let request: Value = serde_json::from_str(include_str!(
            "../../mp-protocol/fixtures/message.attachments.request.json"
        ))
        .expect("fixture is JSON");
        let address = request["params"].clone();
        let listing = message_attachments(&door, address.clone()).expect("a listing");
        let parts: Vec<(u32, &str)> = listing
            .attachments
            .iter()
            .map(|a| (a.part, a.name.as_str()))
            .collect();
        assert_eq!(parts, vec![(1, "Rechnung.pdf"), (0, "image001.png")]);
        let seen = door.seen.borrow();
        assert_eq!(seen[0].0, "message.attachments");
        assert_eq!(seen[0].1, address);
    }

    #[test]
    fn list_messages_asks_for_the_whole_mailbox() {
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.list.response.json"
        )));
        let rows = list_messages(&door, "work", "inbox").expect("rows");
        assert_eq!(rows.len(), 2);
        let seen = door.seen.borrow();
        assert_eq!(seen[0].0, "message.list");
        assert_eq!(
            seen[0].1,
            json!({"account": "work", "mailbox": "inbox", "limit": null})
        );
    }

    /// The default `list_stream` over a door that answers only `call` is the
    /// `message.list` listing, asked for whole, head and rows.
    #[test]
    fn the_default_list_stream_is_the_message_list_listing() {
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.list.response.json"
        )));
        let listing = door.list_stream("work", "Inbox").expect("a listing");
        assert_eq!(listing.account, "work");
        assert_eq!(
            listing.mailbox, "inbox",
            "the resolved id, not the spelling"
        );
        assert_eq!(listing.total, 2);
        assert_eq!(listing.messages.len(), 2);
        assert_eq!(listing.messages[0].id, 3141);
        let seen = door.seen.borrow();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "message.list");
        assert_eq!(
            seen[0].1,
            json!({"account": "work", "mailbox": "Inbox", "limit": null})
        );

        // An answer with no head keeps the request's, and counts its rows.
        let bare = Canned::new(json!({"messages": [{"id": 7}]}));
        let listing = bare.list_stream("work", "inbox").expect("a listing");
        assert_eq!(
            (
                listing.account.as_str(),
                listing.mailbox.as_str(),
                listing.total
            ),
            ("work", "inbox", 1)
        );
    }

    /// The default `list_conversations` refuses with an error naming the
    /// method and asks the door nothing; `thread_expanded` is `message.thread`
    /// with the listed mailbox preferred and the drafts included (#0142).
    #[test]
    fn the_default_conversation_list_refuses_and_the_expansion_asks_the_thread() {
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.thread.drafts.response.json"
        )));
        let error = door
            .list_conversations("work", "inbox")
            .expect_err("no non-streamed method answers it");
        assert!(
            format!("{error:#}").starts_with("message.list_conversations: "),
            "{error:#}"
        );
        assert!(door.seen.borrow().is_empty(), "nothing was asked");

        let thread = door
            .thread_expanded("work", 3141, "inbox")
            .expect("a thread");
        assert_eq!(
            thread.messages.last().and_then(|m| m.draft_id.as_deref()),
            Some("c3f1a2b4d5e6f708")
        );
        let seen = door.seen.borrow();
        assert_eq!(seen[0].0, "message.thread");
        assert_eq!(
            seen[0].1,
            json!({"account": "work", "row_id": 3141, "prefer_mailbox": "inbox",
                   "include_drafts": true})
        );
    }

    /// A row missing everything but its identity still decodes, and a row
    /// that cannot decode at all costs itself and not the list.
    #[test]
    fn a_sparse_or_broken_row_does_not_stop_the_list() {
        let answer = json!({"messages": [{"id": 7}, {"id": "not a number"}]});
        let rows = decode_message_rows(&answer);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, 7);
        assert_eq!(rows[0].subject, "");
        assert_eq!(rows[1], MessageListRow::default());
    }

    #[test]
    fn the_mailbox_list_fixture_decodes_into_sidebar_rows() {
        let answer = fixture_result(include_str!(
            "../../mp-protocol/fixtures/mailbox.list.response.json"
        ));
        let rows = decode_mailbox_rows(&answer);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[4].slug, "Newsletters");
        assert_eq!(rows[4].unread, 12);
        assert_eq!(rows[0].server.as_deref(), Some("INBOX"));
        assert_eq!(
            rows[1].server, None,
            "the local Drafts view has no server folder"
        );
        assert_eq!(rows[0].policy, mp_protocol::state::FolderPolicy::Sync);
        let totals = totals_by_slug(&rows);
        assert_eq!(totals.get("archive"), Some(&1408));
        assert_eq!(totals.get("drafts"), Some(&2));
    }

    #[test]
    fn the_thread_fixture_decodes_through_the_typed_read() {
        let door = Canned::new(fixture_result(include_str!(
            "../../mp-protocol/fixtures/message.thread.response.json"
        )));
        let listing = thread(&door, "work", 3141).expect("a thread");
        assert_eq!(listing.account, "work");
        assert!(!listing.messages.is_empty());
        assert_eq!(listing.messages[0].id, 3141);
        assert_eq!(
            door.seen.borrow()[0].1,
            json!({"account": "work", "row_id": 3141})
        );
    }

    #[test]
    fn a_search_hit_carries_its_mailbox_and_its_body() {
        let answer = json!({"hits": [
            {"id": 1, "uid": 9, "mailbox": "archive", "subject": "s", "body": "hello"},
            {"id": 2, "uid": 3, "mailbox": "inbox"},
        ]});
        let hits = decode_search_hits(&answer);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].mailbox, "archive");
        assert_eq!(hits[0].row.uid, 9);
        assert_eq!(hits[0].body.as_deref(), Some("hello"));
        assert_eq!(hits[1].body, None);
    }

    /// The order a listing names is the one the daemon answered in: the echoed
    /// `order`, or bm25 when a daemon from before PERSO-273 echoes none.
    #[test]
    fn a_search_answer_names_its_order_and_an_old_daemon_ranks() {
        assert_eq!(
            decode_search_order(&json!({"order": "oldest", "hits": []})),
            SearchOrder::Oldest
        );
        assert_eq!(
            decode_search_order(&json!({"order": "newest", "hits": []})),
            SearchOrder::Newest
        );
        assert_eq!(
            decode_search_order(&json!({"account": "work", "hits": []})),
            SearchOrder::Relevance
        );
    }

    #[test]
    fn the_ics_read_decodes_the_base64_the_wire_carries() {
        let door = Canned::new(json!({"ics": BASE64.encode(b"BEGIN:VCALENDAR")}));
        assert_eq!(
            message_ics(&door, "work", 1).expect("bytes"),
            Some(b"BEGIN:VCALENDAR".to_vec())
        );
        let none = Canned::new(json!({"ics": null}));
        assert_eq!(message_ics(&none, "work", 1).expect("no bytes"), None);
    }

    /// A body the daemon could not get back reads as its sentence, in
    /// parentheses, and a message with no text body as nothing (PERSO-205).
    #[test]
    fn a_body_the_daemon_could_not_get_back_reads_as_its_sentence() {
        let lost = Canned::new(json!({"body": null, "body_unavailable": "not available locally"}));
        assert_eq!(
            message_body(&lost, "work", 1)
                .expect("an answer")
                .as_deref(),
            Some("(not available locally)")
        );
        let fetching = Canned::new(json!({"body": null, "body_pending": "being fetched"}));
        assert_eq!(
            message_body(&fetching, "work", 1)
                .expect("an answer")
                .as_deref(),
            Some("(being fetched)")
        );
        let preview = message_preview(&fetching, "work", 1).expect("an answer");
        assert!(preview.is_transient());
        assert!(message_preview(&lost, "work", 1)
            .expect("an answer")
            .is_transient());
        let empty = Canned::new(json!({"body": null}));
        assert_eq!(message_body(&empty, "work", 1).expect("an answer"), None);
        assert!(!message_preview(&empty, "work", 1)
            .expect("an answer")
            .is_transient());
        let held = Canned::new(json!({"body": "hello"}));
        assert_eq!(
            message_body(&held, "work", 1)
                .expect("an answer")
                .as_deref(),
            Some("hello")
        );
    }

    /// A capped preview read sends `body_limit` and reads `body_truncated`;
    /// an uncapped one sends no limit and reads a whole body.
    #[test]
    fn a_capped_preview_read_asks_for_a_limit_and_reads_the_mark() {
        let capped = MessagePreview::params("work", 7, Some(65_536), false);
        assert_eq!(capped["body_limit"], json!(65_536));
        assert_eq!(capped["row_id"], json!(7));
        assert!(MessagePreview::params("work", 7, None, false)
            .get("body_limit")
            .is_none());
        assert!(capped.get("note").is_none());
        let cut = MessagePreview::from_answer(&json!({"body": "head\n", "body_truncated": true}));
        assert!(cut.truncated);
        assert_eq!(cut.reading_text().as_deref(), Some("head\n"));
        assert!(!MessagePreview::from_answer(&json!({"body": "whole\n"})).truncated);
    }

    /// A preview read asks for the note with `note: true` and reads it off
    /// the answer; an answer with no `note` key is told apart from one with
    /// a `null` note, so the reader knows to ask `note.get` (D4).
    #[test]
    fn a_preview_read_asks_for_the_note_and_tells_an_older_daemon_apart() {
        assert_eq!(
            MessagePreview::params("work", 7, Some(10), true)["note"],
            json!(true)
        );
        let older = MessagePreview::from_answer(&json!({"body": "b"}));
        assert_eq!(older.note, None);
        let none = MessagePreview::from_answer(&json!({"body": "b", "note": null}));
        assert_eq!(none.note, Some(None));
        let noted = MessagePreview::from_answer(&json!({
            "body": "b",
            "note": {
                "id": "anoteid1",
                "account": "work",
                "message_id": "k@x",
                "preset": "r",
                "text": "say yes",
                "state": "open",
                "created": "2026-12-11T10:00:00Z",
                "updated": "2026-12-11T10:00:00Z",
            },
            "note_label": "Reply",
        }));
        let note = noted.note.flatten().expect("the note");
        assert_eq!(note.id, "anoteid1");
        assert_eq!(noted.note_label.as_deref(), Some("Reply"));
    }

    #[test]
    fn an_invite_read_answers_none_for_a_null_event() {
        let door = Canned::new(json!({"event": null}));
        assert!(message_invite(&door, "work", 1).expect("answer").is_none());
    }

    /// The two committed notification fixtures are the two shapes that must
    /// not become a row delta: a removal of a draft, and a counts-scoped
    /// invalidate.
    #[test]
    fn the_committed_remove_and_invalidate_fixtures_are_not_row_deltas() {
        let remove = fixture_event(include_str!(
            "../../mp-protocol/fixtures/notification.state_remove.json"
        ));
        assert_eq!(MessageRowDelta::decode(&remove), None);
        assert_eq!(
            draft_resource_account(remove.payload["resource"].as_str().unwrap()),
            Some("tum")
        );
        let counts = fixture_event(include_str!(
            "../../mp-protocol/fixtures/notification.state_invalidate.json"
        ));
        assert_eq!(MessageRowDelta::decode(&counts), None);
    }

    fn envelope(kind: &str, payload: Value) -> EventEnvelope {
        EventEnvelope {
            instance_id: "i".to_string(),
            revision: 1,
            kind: kind.to_string(),
            payload,
        }
    }

    fn row(id: i64, uid: i64, date_sort: &str) -> MessageListRow {
        MessageListRow {
            id,
            uid,
            date_sort: date_sort.to_string(),
            ..MessageListRow::default()
        }
    }

    /// Every kind a delta is decoded from is a domain kind the protocol
    /// defines, and the decision's `message.row`, which the daemon never
    /// published, decodes to nothing.
    #[test]
    fn deltas_decode_from_the_protocols_domain_kinds_only() {
        for kind in [KIND_REMOVE, KIND_INVALIDATE] {
            assert!(mp_protocol::events::is_domain_kind(kind), "{kind}");
        }
        let replace = envelope(
            "message.row",
            json!({"account": "a", "mailbox": "inbox",
                   "message": {"id": 2, "uid": 20, "date_sort": "2024-01-02"}}),
        );
        assert!(!mp_protocol::events::is_domain_kind(&replace.kind));
        assert_eq!(MessageRowDelta::decode(&replace), None);
    }

    #[test]
    fn deltas_fold_into_a_held_list() {
        let mut held = vec![
            row(3, 30, "2024-01-03"),
            row(2, 20, "2024-01-02"),
            row(1, 10, "2024-01-01"),
        ];

        // A remove by uid, which the typed row carries.
        let remove = MessageRowDelta::decode(&envelope(
            "state.remove",
            json!({"resource": "message:a/inbox/30"}),
        ))
        .expect("a remove");
        assert_eq!(remove.account(), "a");
        assert!(apply_row_delta(&mut held, "inbox", &remove));
        assert_eq!(held.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2, 1]);

        // Another mailbox is a no-op; an invalidate owes a refetch.
        assert!(apply_row_delta(&mut held, "archive", &remove));
        let stale = MessageRowDelta::decode(&envelope(
            "state.invalidate",
            json!({"resource": "mailbox:a/inbox", "scope": {"query": "list"}}),
        ))
        .expect("an invalidate");
        assert!(!apply_row_delta(&mut held, "inbox", &stale));
        assert_eq!(held.len(), 2);
    }

    #[test]
    fn a_nested_mailbox_keeps_its_slashes_in_a_message_resource() {
        assert_eq!(
            message_resource("message:a/Projects/2024/17"),
            Some(("a".to_string(), "Projects/2024".to_string(), 17))
        );
        assert_eq!(message_resource("draft:a/x"), None);
        assert_eq!(
            mailbox_resource("mailbox:a/Projects/2024"),
            Some(("a".to_string(), "Projects/2024".to_string()))
        );
    }
}
