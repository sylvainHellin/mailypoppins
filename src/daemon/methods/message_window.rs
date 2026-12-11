//! `message.list_window`: a run of one mailbox's rows around a place, with the
//! mailbox's total and the run's position, read without reading the rest of
//! the mailbox (D3a).
//!
//! The rows are [`crate::store::window::list_window`]'s, a slice of
//! `message.list`'s order (`date_sort DESC, id DESC`) read on the
//! `messages_list` index, and each is a lean [`ListRow`]: the fields a list
//! draws, its `ord` and the `key` that completes the answer's
//! `selector_prefix` into the row's selector.
//!
//! A cursor is a gap between two rows, `(date, id)`, spelled as base64url of
//! `w1 NUL date NUL id NUL account NUL mailbox`. The account and mailbox are
//! in it so a cursor of another mailbox is refused rather than read as a
//! place in this one; the daemon issues cursors and a client hands them back
//! unread.
//!
//! Every parameter is bounded before the store is touched: `before + after`
//! is cut to [`LIST_WINDOW_MAX_ROWS`], a cursor is at most
//! [`MAX_CURSOR_CHARS`] characters, and a position past the end is the end.
//! `view: "conversations"` is refused until the unit that adds it.
//!
//! A `filter {text, flagged, noted}` (D3c) keeps the rows the TUI's in-list
//! filter keeps: [`mp_core::list_filter::row_matches`] on the row's shown
//! subject, sender, recipient and date, the `\Flagged` flag, a note. The rule
//! is Rust (case folding beyond ASCII, display names, the date as shown), so
//! a filtered read walks the mailbox once on `messages_list`, every text
//! bound, none of it in the SQL; the window's places then count the kept rows
//! and the answer adds `filtered_total`. `message.window_ids` answers every
//! kept id, what select all acts on.

use std::path::PathBuf;
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use futures::future::BoxFuture;
use serde_json::{Map, Value};

use mp_core::list_filter::{needle, row_matches};
use mp_protocol::listing::{
    ListRow, MessageListWindow, MessageWindowIds, LIST_FILTER_MAX_CHARS, LIST_WINDOW_MAX_ROWS,
    METHOD_MESSAGE_LIST_WINDOW, METHOD_MESSAGE_WINDOW_IDS,
};
use mp_protocol::RpcError;

use crate::config::AccountConfig;
use crate::selector::Selector;
use crate::store::pool::read_store;
use crate::store::read;
use crate::store::window::{self, Anchor, FilterRow, ListKey, Window};

use super::super::config::ConfigStore;
use super::super::dispatch::{
    CancelToken, ClientCtx, Dispatcher, DomainError, Method, MethodKind, MethodSpec, Outcome,
};
use super::super::list_patch::{self, list_row};
use super::super::notes::NoteMarks;
use super::super::state::CanonicalState;
use super::{internal, invalid_params, only_params, string_param};

/// The windowed listing and the ids of a filtered listing, queries: they
/// read the store and change nothing. Durable, as every read is.
pub const MESSAGE_WINDOW_METHOD_SPECS: [MethodSpec; 2] = [
    MethodSpec::new(METHOD_MESSAGE_LIST_WINDOW, MethodKind::Query, 1),
    MethodSpec::new(METHOD_MESSAGE_WINDOW_IDS, MethodKind::Query, 1),
];

/// The longest cursor accepted. A daemon-issued one is about sixty
/// characters plus the account and mailbox names; anything near this is not
/// one and is refused before it is decoded.
pub const MAX_CURSOR_CHARS: usize = 4096;

/// The version tag every cursor starts with.
const CURSOR_TAG: &str = "w1";

/// The parameters `message.list_window` takes.
const PARAMS: [&str; 7] = [
    "account", "mailbox", "view", "anchor", "before", "after", "filter",
];

/// `message.list_window`.
pub struct MessageListWindowMethod {
    /// The live configuration, so a reload is visible to the next call.
    config: Arc<ConfigStore>,
    /// The event state whose revision an answer carries as `as_of`.
    canonical: Arc<CanonicalState>,
}

/// The parameters `message.window_ids` takes.
const IDS_PARAMS: [&str; 3] = ["account", "mailbox", "filter"];

/// The members a `filter` object takes.
const FILTER_MEMBERS: [&str; 3] = ["text", "flagged", "noted"];

/// `message.window_ids`.
pub struct MessageWindowIdsMethod {
    config: Arc<ConfigStore>,
    canonical: Arc<CanonicalState>,
}

/// Register `message.list_window` and `message.window_ids` on `dispatcher`.
pub fn register(
    dispatcher: &mut Dispatcher,
    config: Arc<ConfigStore>,
    canonical: Arc<CanonicalState>,
) {
    dispatcher.register(Arc::new(MessageListWindowMethod {
        config: Arc::clone(&config),
        canonical: Arc::clone(&canonical),
    }));
    dispatcher.register(Arc::new(MessageWindowIdsMethod { config, canonical }));
}

impl Method for MessageWindowIdsMethod {
    fn spec(&self) -> MethodSpec {
        MESSAGE_WINDOW_METHOD_SPECS[1]
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let result = async {
                only_params(METHOD_MESSAGE_WINDOW_IDS, &params, &IDS_PARAMS)?;
                let filter = filter_param(&params)?;
                let name = string_param(&params, "account")?;
                let wanted = string_param(&params, "mailbox")?;
                let accounts = self.config.accounts();
                let account = super::account::ready_account(&accounts, &name)?;
                let mailbox = super::message::resolve_mailbox(account, &wanted)?;
                let path = crate::config::store_path(&name);
                let notes = super::super::notes::path();
                // Read before the ids: an event at or below it is in them.
                let as_of = self.canonical.revision().get();
                tokio::task::spawn_blocking(move || {
                    let store = read_store(&path)
                        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
                    let filter = filter.unwrap_or_default();
                    let marks = filter.marks(&notes);
                    let (ids, total) = window::filtered_ids(
                        &store,
                        &name,
                        &mailbox,
                        &mut filter.keep(&name, &marks),
                    )
                    .map_err(|e| internal(format!("listing the ids of {name}/{mailbox}: {e:#}")))?;
                    let answer = MessageWindowIds {
                        account: name,
                        as_of,
                        ids,
                        mailbox,
                        total: total as u64,
                    };
                    serde_json::to_value(answer)
                        .map_err(|e| internal(format!("serialising the ids: {e}")))
                })
                .await
                .map_err(|e| internal(format!("the window ids worker did not finish: {e}")))?
            }
            .await;
            result.map(Outcome::query).map_err(DomainError::from)
        })
    }
}

/// A list filter, validated: the rows it keeps match its text and carry each
/// mark it asks for.
#[derive(Clone, Debug, Default)]
struct Filter {
    /// The typed text as [`needle`] folds it; empty keeps every text.
    needle: String,
    flagged: bool,
    noted: bool,
}

impl Filter {
    /// Whether the filter keeps every row.
    fn keeps_all(&self) -> bool {
        self.needle.is_empty() && !self.flagged && !self.noted
    }

    /// The note marks the filter tests, read only when it asks for notes.
    fn marks(&self, notes: &std::path::Path) -> NoteMarks {
        if self.noted {
            NoteMarks::load(notes)
        } else {
            NoteMarks::default()
        }
    }

    /// The predicate of the rows of `account` the filter keeps, the marks
    /// cheapest first and the text last.
    fn keep<'f>(
        &'f self,
        account: &'f str,
        marks: &'f NoteMarks,
    ) -> impl FnMut(&FilterRow<'_>) -> bool + 'f {
        move |row| {
            (!self.flagged || row.flags().flagged)
                && (!self.noted || marks.of_message_id(account, row.message_id).is_some())
                && (self.needle.is_empty()
                    || row_matches(
                        row.subject,
                        row.from,
                        row.to,
                        row.date_display,
                        &self.needle,
                    ))
        }
    }
}

/// The `filter` object, `None` when absent or `null`: `text` a string of at
/// most [`LIST_FILTER_MAX_CHARS`] characters, `flagged` and `noted` booleans,
/// nothing else.
fn filter_param(params: &Value) -> Result<Option<Filter>, RpcError> {
    let shape = "filter is an object of text (a string), flagged and noted (booleans)";
    let object = match params.get("filter") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(object)) => object,
        Some(_) => return Err(invalid_params(shape)),
    };
    if let Some(unknown) = object
        .keys()
        .find(|key| !FILTER_MEMBERS.contains(&key.as_str()))
    {
        return Err(invalid_params(format!("filter has no {unknown}; {shape}")));
    }
    let text = match object.get("text") {
        None | Some(Value::Null) => "",
        Some(Value::String(text)) => text.as_str(),
        Some(_) => return Err(invalid_params(shape)),
    };
    let chars = text.chars().count();
    if chars > LIST_FILTER_MAX_CHARS {
        return Err(invalid_params(format!(
            "filter text is {chars} characters, over the {LIST_FILTER_MAX_CHARS} accepted"
        )));
    }
    let mark = |member: &str| match object.get(member) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(on)) => Ok(*on),
        Some(_) => Err(invalid_params(shape)),
    };
    Ok(Some(Filter {
        needle: needle(text),
        flagged: mark("flagged")?,
        noted: mark("noted")?,
    }))
}

impl Method for MessageListWindowMethod {
    fn spec(&self) -> MethodSpec {
        MESSAGE_WINDOW_METHOD_SPECS[0]
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let result = async {
                let accounts = self.config.accounts();
                let read = WindowRead::resolve(&params, &accounts)?;
                let (mark, as_of) = marked(&self.canonical, &read.name);
                tokio::task::spawn_blocking(move || read.run(as_of, &mark))
                    .await
                    .map_err(|e| internal(format!("the window worker did not finish: {e}")))?
            }
            .await;
            result.map(Outcome::query).map_err(DomainError::from)
        })
    }
}

/// The mark and the `as_of` of a window read of `account`, before its rows.
///
/// `as_of` is read before the rows, so an event at or below it is in them.
/// The mark is taken before `as_of` and asked after the rows (D3g): a change
/// the rows hold whose patch is published after the mark is then either
/// above `as_of` and counted unsettled, or at or below it and dropped.
fn marked(canonical: &CanonicalState, account: &str) -> (list_patch::Mark, u64) {
    let mark = list_patch::Mark::before(canonical, account);
    let as_of = canonical.revision().get();
    (mark, as_of)
}

/// An anchor as the request spelled it, before its cursor is checked against
/// the resolved account and mailbox.
enum Requested {
    Anchor(Anchor),
    Cursor(String),
}

/// A window, validated and resolved, not yet read.
struct WindowRead {
    name: String,
    mailbox: String,
    anchor: Anchor,
    before: usize,
    after: usize,
    /// The store, resolved on the calling thread (the data root of a test is
    /// thread-local, `docs/lessons-learned.md`).
    path: PathBuf,
    /// The notes file the rows' `note` is read from.
    notes: PathBuf,
    /// The list filter, `None` when the request gave none.
    filter: Option<Filter>,
}

impl WindowRead {
    /// Validate every parameter, gate the account and resolve the mailbox.
    fn resolve(params: &Value, accounts: &[AccountConfig]) -> Result<WindowRead, RpcError> {
        only_params(METHOD_MESSAGE_LIST_WINDOW, params, &PARAMS)?;
        let filter = filter_param(params)?;
        match params.get("view") {
            None | Some(Value::Null) => {}
            Some(Value::String(view)) if view == "messages" => {}
            Some(Value::String(view)) if view == "conversations" => {
                return Err(invalid_params(
                    "message.list_window does not serve view \"conversations\" yet; \
                     it takes \"messages\"",
                ))
            }
            Some(other) => {
                return Err(invalid_params(format!(
                    "view {other} is not \"messages\", the one view message.list_window serves"
                )))
            }
        }
        let name = string_param(params, "account")?;
        let wanted = string_param(params, "mailbox")?;
        let before = count_param(params, "before")?;
        let after = count_param(params, "after")?;
        let requested = anchor_param(params.get("anchor"))?;

        let account = super::account::ready_account(accounts, &name)?;
        let mailbox = super::message::resolve_mailbox(account, &wanted)?;
        let anchor = match requested {
            Requested::Anchor(anchor) => anchor,
            Requested::Cursor(cursor) => Anchor::Gap(decode_cursor(&cursor, &name, &mailbox)?),
        };

        let max = u64::from(LIST_WINDOW_MAX_ROWS);
        let after = after.min(max);
        let before = before.min(max - after);
        Ok(WindowRead {
            path: crate::config::store_path(&name),
            notes: super::super::notes::path(),
            name,
            mailbox,
            anchor,
            // Both are at most LIST_WINDOW_MAX_ROWS, which every usize holds.
            before: before as usize,
            after: after as usize,
            filter,
        })
    }

    /// Read the window and build the answer, `unsettled` as `mark` says once
    /// the last row is read.
    fn run(self, as_of: u64, mark: &list_patch::Mark) -> Result<Value, RpcError> {
        let WindowRead {
            name,
            mailbox,
            anchor,
            before,
            after,
            path,
            notes,
            filter,
        } = self;
        let store = read_store(&path)
            .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
        let windowing = |e: anyhow::Error| internal(format!("windowing {name}/{mailbox}: {e:#}"));
        // A filter that keeps every row reads as no filter, and only counts.
        // A filtered window's places (`position`, the edges, its `total`) are
        // in the kept rows; the answer's `total` stays the mailbox's.
        let (window, marks, mailbox_total) =
            match filter.as_ref().filter(|filter| !filter.keeps_all()) {
                None => {
                    let window =
                        window::list_window(&store, &name, &mailbox, anchor, before, after)
                            .map_err(windowing)?;
                    let total = window.total;
                    (window, NoteMarks::load(&notes), total)
                }
                Some(filter) => {
                    let marks = NoteMarks::load(&notes);
                    let filtered = window::filtered_window(
                        &store,
                        &name,
                        &mailbox,
                        anchor,
                        before,
                        after,
                        &mut filter.keep(&name, &marks),
                    )
                    .map_err(windowing)?;
                    (filtered.window, marks, filtered.mailbox_total)
                }
            };
        // The twins of the rows (PERSO-244) are read from the whole mailbox,
        // after the window's snapshot, as a limited `message.list` reads them.
        let twins = read::twins_of(&store, &name, window.rows.iter().map(|(row, _)| row))
            .map_err(windowing)?;
        let unsettled = mark.unsettled();

        let rows = window
            .rows
            .iter()
            .map(|dated| list_row(&name, dated, &twins, &marks))
            .collect();
        let mut answer = answer(&name, &mailbox, &window, rows, as_of);
        answer.unsettled = unsettled;
        if filter.is_some() {
            answer.filtered_total = Some(window.total as u64);
            answer.total = mailbox_total as u64;
        }
        serde_json::to_value(answer)
            .map_err(|e| internal(format!("serialising {name}/{mailbox}: {e}")))
    }
}

/// The answer around `rows`, which are `window`'s rows already built.
fn answer(
    name: &str,
    mailbox: &str,
    window: &Window,
    rows: Vec<ListRow>,
    as_of: u64,
) -> MessageListWindow {
    MessageListWindow {
        account: name.to_string(),
        after_cursor: encode_cursor(window.after_gap(), name, mailbox),
        anchor_index: window.anchor_index as u64,
        as_of,
        at_end: window.at_end(),
        at_start: window.at_start(),
        before_cursor: encode_cursor(window.before_gap(), name, mailbox),
        filtered_total: None,
        mailbox: mailbox.to_string(),
        position: window.position as u64,
        rows,
        selector_prefix: Selector::mailbox_prefix(name, mailbox),
        total: window.total as u64,
        unsettled: false,
    }
}

/// `before` or `after`: a non-negative integer, `0` when absent.
fn count_param(params: &Value, name: &str) -> Result<u64, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value.as_u64().ok_or_else(|| {
            invalid_params(format!("{name} is a non-negative integer, not {value}"))
        }),
    }
}

/// The `anchor` object: exactly one of its forms, `ord` only beside `id`.
fn anchor_param(anchor: Option<&Value>) -> Result<Requested, RpcError> {
    const FORMS: [&str; 6] = ["id", "edge", "date", "position", "after", "before"];
    let shape = "anchor is an object with exactly one of id (with an optional ord), \
                 edge, date, position, after or before";
    let Some(Value::Object(object)) = anchor else {
        return Err(invalid_params(shape));
    };
    if let Some(unknown) = object
        .keys()
        .find(|key| !FORMS.contains(&key.as_str()) && key.as_str() != "ord")
    {
        return Err(invalid_params(format!("anchor has no {unknown}; {shape}")));
    }
    let mut forms = FORMS.iter().filter(|form| object.contains_key(**form));
    let (Some(form), None) = (forms.next(), forms.next()) else {
        return Err(invalid_params(shape));
    };
    if *form != "id" && object.contains_key("ord") {
        return Err(invalid_params("anchor takes ord only beside id"));
    }
    let value = &object[*form];
    let anchor = match *form {
        "id" => Anchor::Row {
            id: value
                .as_i64()
                .ok_or_else(|| invalid_params(format!("anchor id is an integer, not {value}")))?,
            fallback: ord_param(object)?,
        },
        "edge" => match value.as_str() {
            Some("start") => Anchor::Start,
            Some("end") => Anchor::End,
            _ => {
                return Err(invalid_params(format!(
                    "anchor edge is \"start\" or \"end\", not {value}"
                )))
            }
        },
        "date" => Anchor::Date(end_of_day(value)?),
        "position" => Anchor::Position(value.as_u64().ok_or_else(|| {
            invalid_params(format!(
                "anchor position is a non-negative integer, not {value}"
            ))
        })?),
        _ => {
            let cursor = value.as_str().ok_or_else(|| {
                invalid_params(format!("anchor {form} is a cursor string, not {value}"))
            })?;
            return Ok(Requested::Cursor(cursor.to_string()));
        }
    };
    Ok(Requested::Anchor(anchor))
}

/// The `ord` beside an `id`, the key the row had.
fn ord_param(object: &Map<String, Value>) -> Result<Option<ListKey>, RpcError> {
    let Some(ord) = object.get("ord") else {
        return Ok(None);
    };
    match ord.as_array().map(Vec::as_slice) {
        Some([date, id]) => match (date.as_i64(), id.as_i64()) {
            (Some(date), Some(id)) => Ok(Some((date, id))),
            _ => Err(invalid_params(format!(
                "anchor ord is two integers, not {ord}"
            ))),
        },
        _ => Err(invalid_params(format!(
            "anchor ord is two integers, not {ord}"
        ))),
    }
}

/// The last second of the UTC day a `YYYY-MM-DD` names, as a unix time.
fn end_of_day(value: &Value) -> Result<i64, RpcError> {
    let refuse = || invalid_params(format!("anchor date is a YYYY-MM-DD day, not {value}"));
    let text = value.as_str().ok_or_else(refuse)?;
    let shaped = text.len() == 10
        && text.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    if !shaped {
        return Err(refuse());
    }
    let day = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| refuse())?;
    let midnight = day.and_hms_opt(0, 0, 0).ok_or_else(refuse)?.and_utc();
    Ok(midnight.timestamp() + 86_399)
}

/// The cursor of the gap `gap` in `account`'s `mailbox`.
fn encode_cursor(gap: ListKey, account: &str, mailbox: &str) -> String {
    let (date, id) = gap;
    URL_SAFE_NO_PAD.encode(format!("{CURSOR_TAG}\0{date}\0{id}\0{account}\0{mailbox}"))
}

/// The gap `cursor` names, when it is a cursor of `account`'s `mailbox`.
fn decode_cursor(cursor: &str, account: &str, mailbox: &str) -> Result<ListKey, RpcError> {
    let refuse = || {
        invalid_params(format!(
            "anchor cursor is not a cursor of {account}/{mailbox} this daemon issued"
        ))
    };
    if cursor.is_empty() || cursor.len() > MAX_CURSOR_CHARS {
        return Err(refuse());
    }
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| refuse())?;
    let text = String::from_utf8(bytes).map_err(|_| refuse())?;
    let mut parts = text.splitn(5, '\0');
    let (Some(CURSOR_TAG), Some(date), Some(id), Some(of_account), Some(of_mailbox)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(refuse());
    };
    if of_account != account || of_mailbox != mailbox {
        return Err(refuse());
    }
    let date = date.parse::<i64>().map_err(|_| refuse())?;
    let id = id.parse::<i64>().map_err(|_| refuse())?;
    Ok((date, id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_window_cursor_round_trips_and_refuses_another_mailbox() {
        for gap in [
            (0, 0),
            (i64::MAX, i64::MAX),
            (i64::MIN, i64::MIN),
            (-43_200, 17),
        ] {
            let cursor = encode_cursor(gap, "alpha", "Team/Reports");
            assert_eq!(
                decode_cursor(&cursor, "alpha", "Team/Reports").unwrap(),
                gap
            );
            assert!(decode_cursor(&cursor, "alpha", "inbox").is_err());
            assert!(decode_cursor(&cursor, "beta", "Team/Reports").is_err());
        }
    }

    #[test]
    fn list_window_end_of_day_is_the_days_last_second() {
        assert_eq!(
            end_of_day(&Value::from("2024-01-03")).unwrap(),
            1_704_067_200 + 3 * 86_400 - 1
        );
        for bad in ["2024-1-3", "+275760-09-13", "2024-02-30", "２０２４-01-01"] {
            assert!(end_of_day(&Value::from(bad)).is_err(), "{bad}");
        }
    }
}
