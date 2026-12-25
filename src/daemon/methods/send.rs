//! The `send.*` family: the three sends, the undo-send hold and the operator's
//! outbox (P4-U12, P6-U2).
//!
//! Everything that puts a message on the wire, and everything that answers for
//! one that is still on its way. Eight methods:
//!
//! ```text
//! send.approved        {account, hold?}          -> {operation_id, held?}
//! send.cancel_hold     {operation_id}            -> {cancelled, operation_id, revision}
//! send.draft           {account, selector, hold?} -> {operation_id, held?}
//! send.hold_status     {account?}                -> HoldListing
//! send.invite          {account, subject, start, …} -> {operation_id}
//! send.outbox_discard  {account, row_id}         -> {discarded, row_id, message_id, revision}
//! send.outbox_list     {account}                 -> OutboxListing
//! send.outbox_retry    {account, row_id}         -> {operation_id}
//! ```
//!
//! ## Everything here is [`CancelScope::Durable`]
//!
//! A send is the one thing in this program that cannot be undone by closing a
//! window. A submission abandoned because a client disconnected is exactly the
//! ambiguous state [`crate::outbox::sweep_pending_sends`] has to park for a
//! human, so manufacturing that state on every dropped socket would be the
//! opposite of what the durable outbox is for. A client that wants a send
//! stopped calls `operation.cancel`, which is a decision.
//!
//! ## The kinds, and the one that is not obvious
//!
//! `send.outbox_retry` is an [`MethodKind::Operation`] and not a command: it
//! re-arms one row and then submits it over SMTP and APPENDs it to the Sent
//! mailbox, which is an unbounded network round trip whose progress a GUI wants
//! to watch. A command that took thirty seconds and reported one revision would
//! be a lie about what it did. `send.outbox_discard` really is one committed
//! transaction against the local store (on a Graph account it also records
//! the server cleanup the next resume carries out), and `send.outbox_list`
//! reads.
//!
//! ## What stays in the client
//!
//! The preview, the `[y/N]` prompt and `--all-accounts`. A daemon has no stdin,
//! and a daemon that asked a question would have to invent a way to be
//! answered; `--all-accounts` is a loop over configured accounts in
//! configuration order whose per-account summary and exit code are rendering, so
//! `account` is a required parameter here and a caller that sends
//! `all_accounts` is told rather than quietly served one account.
//!
//! ## The undo-send hold is here, and it is a boolean
//!
//! `SND-04` moved into the daemon in P6-U2, as [`super::super::hold`]. What
//! reaches this file is one optional `hold: bool` on `send.draft` and
//! `send.approved`, defaulting to `false`: the daemon resolves
//! `email.send_hold_secs` from the configuration it already owns, so a client
//! that read the file itself and passed a number would leave the policy where
//! #0090 put it.
//!
//! `ANO-7` therefore stays true without a line of client code. `mp draft send` and
//! `mp draft send-approved` pass no `hold` at all, so they bypass the window by
//! construction, and `send.invite` takes no `hold` in any form: an invitation
//! has no undo key behind it. `hold_secs` and `countdown` are refused on all
//! three, because the window is not the caller's to name.
//!
//! ## `send.invite` takes three parameters the CLI adds
//!
//! `uid` so the UID the user read in the preview is the UID that goes out (the
//! client mints it while previewing, because the preview is client-side), and
//! `signature`/`no_signature` because the two global flags are the client's and
//! an invitation has no editable draft to carry a signature in the body of.
//! Absent, the daemon mints a UID and resolves the account's own signature.
//! `zone` and `all_day` read the times as `event.create` does, since
//! `mp event create` sends this on an account without a server calendar
//! (PERSO-437).
//!
//! An invitation observes its cancel token at its commit point, after the
//! `VEVENT` and the message are built and immediately before the durable
//! submission, through [`commit_point`]: an invitation cancelled before then is
//! dropped unsent and leaves no outbox row. A cancel that lands once the
//! submission has started cannot recall it.
//!
//! ## Which retries are allowed
//!
//! [`crate::outbox::retry`]'s rule is that only a `failed` row may be re-armed:
//! a row that is mid-flight cannot be re-armed under the send path's feet. One
//! state more is accepted here, and it is the one the dedup search exists for: a
//! row waiting for an APPEND that has *already been attempted* (`attempts > 0`)
//! is a row whose copy may or may not have been filed, and a retry re-drives
//! that APPEND behind the Message-ID search rather than re-arming anything. A
//! row nobody has attempted yet is refused, because somebody may be inside its
//! APPEND right now.
//!
//! One retry per account runs at a time ([`account_lock`]), and while one is
//! running the row's state is that retry's to decide, so a second call is
//! admitted rather than refused on a state it is watching change; its operation
//! then fails if the first one left nothing to do.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::{json, Value};

use mp_protocol::send::{
    ApprovedOutcome, OutboxCounts, OutboxListing, OutboxRetryOutcome, OutboxRow, RecipientOutcome,
    SendOutcome, SentCopy,
};
use mp_protocol::RpcError;

use crate::config::{AccountConfig, AuthMethod, EmailSettings, SmtpConfig};
use crate::daemon::hold::{HoldPlan, HoldScheduler};
use crate::daemon::runtime::account::off_thread;
use crate::outbox::{self, OutboxState};
use crate::send::draft_change::Admitted;
use crate::store::drafts::DraftRow;

use super::super::config::ConfigStore;
use super::super::dispatch::{
    CancelToken, ClientCtx, Dispatcher, DomainError, Method, MethodKind, MethodSpec, Outcome,
    ResourceId,
};
use super::super::operations::{OperationHandle, OperationId, OperationRegistry, Progress};
use super::super::state::{commit_point, CanonicalState, ConnectionId};
use super::{internal, invalid_params, server_error, string_param};

/// The eight methods of the family, in method-name order.
pub const SEND_METHOD_SPECS: [MethodSpec; 8] = [
    MethodSpec::new("send.approved", MethodKind::Operation, 1),
    MethodSpec::new("send.cancel_hold", MethodKind::Command, 1),
    MethodSpec::new("send.draft", MethodKind::Operation, 1),
    MethodSpec::new("send.hold_status", MethodKind::Query, 1),
    MethodSpec::new("send.invite", MethodKind::Operation, 1),
    MethodSpec::new("send.outbox_discard", MethodKind::Command, 1),
    MethodSpec::new("send.outbox_list", MethodKind::Query, 1),
    MethodSpec::new("send.outbox_retry", MethodKind::Operation, 1),
];

/// Register the family on `dispatcher`.
pub fn register(
    dispatcher: &mut Dispatcher,
    config: Arc<ConfigStore>,
    canonical: Arc<CanonicalState>,
    operations: Arc<OperationRegistry>,
    holds: Arc<HoldScheduler>,
    runtimes: Arc<crate::daemon::server::RuntimeTable>,
) {
    for spec in SEND_METHOD_SPECS {
        dispatcher.register(Arc::new(SendMethod {
            spec,
            config: Arc::clone(&config),
            canonical: Arc::clone(&canonical),
            operations: Arc::clone(&operations),
            holds: Arc::clone(&holds),
            runtimes: Arc::clone(&runtimes),
        }));
    }
}

/// One of the eight, selected by its own [`MethodSpec`].
pub struct SendMethod {
    /// Which of [`SEND_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload is visible to the next send.
    pub config: Arc<ConfigStore>,
    /// The state whose revision a command reports.
    pub canonical: Arc<CanonicalState>,
    /// The registry an operation is started in.
    pub operations: Arc<OperationRegistry>,
    /// Every hold this daemon is carrying.
    pub holds: Arc<HoldScheduler>,
    /// The account runtimes, which a send asks for a drain once it ends, so
    /// what it queued for the server goes out in seconds rather than at the
    /// next sync (#0143).
    pub runtimes: Arc<crate::daemon::server::RuntimeTable>,
}

impl Method for SendMethod {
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
            // The two hold methods before anything else: neither resolves an
            // account, and `send.cancel_hold` does not take one at all.
            match self.spec.name {
                "send.hold_status" => return self.hold_status(&params),
                "send.cancel_hold" => return self.cancel_hold(&params),
                _ => {}
            }
            let snapshot = self.config.snapshot();
            let request = plan(self.spec.name, &params, &snapshot)?;
            match request {
                Request::List(account) => {
                    let listing = listing_off_thread(account).await?;
                    Ok(Outcome::query(to_value("send.outbox_list", &listing)?))
                }
                Request::Discard {
                    account,
                    graph,
                    row_id,
                } => {
                    let Discarded {
                        mut answer,
                        kept_version,
                    } = discard(&account, graph, row_id)?;
                    let mut affected = vec![ResourceId::new(format!("outbox:{account}"))];
                    // A kept invitation version changed the agenda
                    // (`calendar_view::imip_events` now lists it), so an
                    // open one is told to read it again.
                    let revision = if kept_version {
                        affected.push(ResourceId::new(format!(
                            "calendar:{account}/{}",
                            mp_protocol::calendar::IMIP_CALENDAR_ID
                        )));
                        self.canonical
                            .publish(super::calendar::calendar_changed(&account))
                            .get()
                    } else {
                        self.canonical.revision().get()
                    };
                    // In the result as well as in the envelope: a command
                    // reports the revision it moved to, and a client that
                    // renders one row's disappearance reads it beside the row.
                    answer["revision"] = json!(revision);
                    Ok(Outcome::command(answer, revision, affected))
                }
                Request::Operation { work, hold } => {
                    let (id, handle) = self.operations.start(
                        ConnectionId(ctx.connection_id),
                        self.spec.cancel_scope,
                        self.spec.name,
                    );
                    let account = work.account().to_string();
                    let runtimes = Arc::clone(&self.runtimes);
                    let Some(plan) = hold else {
                        tokio::spawn(run(*work, handle, runtimes));
                        return Ok(Outcome::query(json!({"operation_id": id.as_str()})));
                    };
                    // Armed before the timer is spawned, so a `send.hold_status`
                    // called the instant after this answer already sees it.
                    self.holds
                        .arm(&self.canonical, &id, &account, ctx.kind.as_str(), &plan);
                    let token = handle.token.clone();
                    tokio::spawn(super::super::hold::run_held(
                        Arc::clone(&self.holds),
                        Arc::clone(&self.canonical),
                        id.clone(),
                        plan.hold_secs,
                        token,
                        run(*work, handle, runtimes),
                    ));
                    Ok(Outcome::query(
                        json!({"operation_id": id.as_str(), "held": true}),
                    ))
                }
            }
        })
    }
}

impl SendMethod {
    /// `send.hold_status`: what the scheduler is carrying, for one account or
    /// for all of them.
    fn hold_status(&self, params: &Value) -> Result<Outcome, DomainError> {
        only("send.hold_status", params, &["account"])?;
        let account = optional(params, "account");
        let listing = self.holds.listing(account.as_deref());
        Ok(Outcome::query(to_value("send.hold_status", &listing)?))
    }

    /// `send.cancel_hold`: drop one hold and leave the draft approved.
    ///
    /// From any connection, because the hold is addressed by the operation the
    /// send answered with and not by the window that made it: a countdown
    /// every client renders is a countdown every client may stop.
    fn cancel_hold(&self, params: &Value) -> Result<Outcome, DomainError> {
        only("send.cancel_hold", params, &["operation_id"])?;
        let id = OperationId::new(string_param(params, "operation_id")?);
        if !self.holds.cancel(&self.canonical, &self.operations, &id) {
            // An id that never named a hold and one whose hold has already
            // fired are the same refusal: a cancel is not a recall.
            return Err(invalid_params(format!("no hold is running for {id}")).into());
        }
        let revision = self.canonical.revision().get();
        Ok(Outcome::command(
            json!({"cancelled": true, "operation_id": id.as_str(), "revision": revision}),
            revision,
            vec![ResourceId::new(format!("operation:{id}"))],
        ))
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// One validated request: everything a refusal can be made of is decided here,
/// before an operation id exists, because a client that was handed an id for
/// work that cannot happen has to unpick a lie.
enum Request {
    /// `send.outbox_list` of the account named, read once planned.
    List(String),
    Discard {
        /// The account's name, which is all a discard reads it for.
        account: String,
        /// A Microsoft Graph account, whose discarded rows leave a server
        /// cleanup behind ([`outbox::discard_graph`]).
        graph: bool,
        row_id: i64,
    },
    Operation {
        /// What the operation performs, now or when the window elapses.
        work: Box<Work>,
        /// The window to wait out first, `None` when the caller asked for no
        /// hold, when this method takes none, or when `email.send_hold_secs`
        /// is zero.
        hold: Option<HoldPlan>,
    },
}

/// The work one operation performs.
enum Work {
    Draft {
        account: AccountConfig,
        row: DraftRow,
        /// The draft as its countdown began, `None` for a send without one.
        admitted: Option<Admitted>,
        email: EmailSettings,
        secrets: crate::secrets::SecretsBackendKind,
    },
    Approved {
        account: AccountConfig,
        /// The approved drafts by id as the batch's countdown began, `None` for
        /// a batch without one.
        admitted: Option<HashMap<String, Admitted>>,
        email: EmailSettings,
        secrets: crate::secrets::SecretsBackendKind,
    },
    Invite {
        account: AccountConfig,
        plan: crate::invite::InvitePlan,
        /// The client's id for it, when it sent one.
        request: Option<InviteId>,
        signature: Option<String>,
        email: EmailSettings,
        secrets: crate::secrets::SecretsBackendKind,
    },
    Retry {
        account: AccountConfig,
        row_id: i64,
        secrets: crate::secrets::SecretsBackendKind,
    },
}

impl Work {
    /// The account this work sends from, which is what a hold is listed under.
    fn account(&self) -> &str {
        &self.config().name
    }

    /// The configuration of the account this work sends from.
    fn config(&self) -> &AccountConfig {
        match self {
            Work::Draft { account, .. }
            | Work::Approved { account, .. }
            | Work::Invite { account, .. }
            | Work::Retry { account, .. } => account,
        }
    }
}

/// The parameters each method takes, and nothing else.
fn allowed(method: &str) -> &'static [&'static str] {
    match method {
        "send.approved" => &["account", "hold"],
        "send.draft" => &["account", "hold", "id", "selector"],
        "send.invite" => &[
            "account",
            "all_day",
            "cc",
            "description",
            "duration",
            "end",
            "location",
            "no_signature",
            "request_id",
            "sequence",
            "signature",
            "start",
            "subject",
            "to",
            "uid",
            "zone",
        ],
        _ => &["account", "row_id"],
    }
}

/// Validate one call, and do the reading a command's refusal is made of;
/// the listing a query reads is left to [`listing_off_thread`].
fn plan(
    method: &str,
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Request, RpcError> {
    only(method, params, allowed(method))?;
    let name = string_param(params, "account")?;
    let account = super::account::configured_account(&snapshot.accounts, &name)?.clone();
    // Every method of the family reads or writes the outbox in the store,
    // which the daemon may still be opening (PERSO-109).
    super::account::opened(&name)?;
    let secrets = snapshot.config.secrets_backend;
    let email = snapshot.config.email.clone();

    match method {
        "send.outbox_list" => Ok(Request::List(account.name)),
        "send.outbox_discard" => Ok(Request::Discard {
            row_id: existing_row(&account.name, params, false)?.id,
            graph: account.auth_method == AuthMethod::Graph,
            account: account.name,
        }),
        "send.outbox_retry" => {
            let row = existing_row(&account.name, params, true)?;
            if !retryable(&row) && !retry_running(&account.name) {
                return Err(invalid_params(format!(
                    "outbox row {} is {}, and only a failed row can be retried",
                    row.id, row.state
                )));
            }
            Ok(Request::Operation {
                work: Box::new(Work::Retry {
                    account,
                    row_id: row.id,
                    secrets,
                }),
                hold: None,
            })
        }
        "send.approved" => {
            // The batch's hold names the first draft it would send, because
            // that is the one a countdown is about; a batch with nothing in it
            // arms no window, so "no approved emails found" is not a sentence
            // a user waits twenty seconds for.
            let hold = hold_plan(params, &email, true, || {
                approved_rows(&account.name)
                    .next()
                    .map(|row| (row.id, row.subject.unwrap_or_default()))
            })?;
            let admitted = hold.as_ref().map(|_| {
                let drafts = crate::config::drafts_dir(&account.name);
                let (parsed, _, _) = crate::store::drafts::index_dir_parsed(&drafts);
                parsed
                    .into_iter()
                    .filter(|(row, _)| row.status == "approved")
                    .map(|(row, draft)| (row.id, Admitted::of(&draft)))
                    .collect()
            });
            Ok(Request::Operation {
                work: Box::new(Work::Approved {
                    account,
                    admitted,
                    email,
                    secrets,
                }),
                hold,
            })
        }
        "send.invite" => {
            // Read now, refused after `plan_invite`, so the Graph refusal stays
            // the first thing an invitation on a Graph account meets.
            let sequence = invite_sequence(params);
            let all_day = invite_all_day(params);
            let request = crate::invite::InviteRequest {
                to: optional(params, "to"),
                cc: optional(params, "cc"),
                subject: optional(params, "subject"),
                start: optional(params, "start"),
                end: optional(params, "end"),
                duration: optional(params, "duration"),
                location: optional(params, "location"),
                description: optional(params, "description"),
                zone: optional(params, "zone"),
                all_day: all_day.as_ref().ok().copied().flatten(),
                sequence: sequence.as_ref().ok().copied().flatten(),
            };
            let plan = crate::invite::plan_invite(
                &account,
                &request,
                params.get("uid").and_then(Value::as_str),
            )
            .map_err(|e| RpcError {
                code: super::INVALID_PARAMS,
                message: format!("{e}"),
                data: Some(json!({"account": account.name})),
            })?;
            sequence?;
            all_day?;
            let request = InviteId::read(params)?;
            if let Some(id) = &request {
                id.first_try(&account.name).map_err(|changed| RpcError {
                    code: super::INVALID_PARAMS,
                    message: changed.to_string(),
                    data: Some(json!({"account": account.name})),
                })?;
            }
            let signature = super::draft::signature_of(&account, params, &email);
            Ok(Request::Operation {
                work: Box::new(Work::Invite {
                    account,
                    plan,
                    request,
                    signature,
                    email,
                    secrets,
                }),
                hold: None,
            })
        }
        _ => {
            let selector = optional(params, "selector");
            let id = optional(params, "id");
            if selector.is_none() && id.is_none() {
                return Err(invalid_params(
                    "send.draft sends one draft: name it with selector (or id)",
                ));
            }
            if let Some(selector) = selector.as_deref() {
                bound_to(selector, &account)?;
            }
            let key = super::draft::addressed_one(params, &account.name)?;
            let row = super::draft::resolve(&account.name, &key)?;
            let hold = hold_plan(params, &email, false, || {
                Some((row.id.clone(), row.subject.clone().unwrap_or_default()))
            })?;
            let admitted = match hold {
                Some(_) => Some(
                    crate::draft::parse_email_draft(&row.path)
                        .map(|draft| Admitted::of(&draft))
                        .map_err(|_| {
                            super::draft::refuse_unparseable(&account.name, &row.id, &row.path)
                        })?,
                ),
                None => None,
            };
            Ok(Request::Operation {
                work: Box::new(Work::Draft {
                    account,
                    row,
                    admitted,
                    email,
                    secrets,
                }),
                hold,
            })
        }
    }
}

/// Refuse a parameter this method does not take, naming the ones it does.
fn only(method: &str, params: &Value, allowed: &[&str]) -> Result<(), RpcError> {
    if let Some(object) = params.as_object() {
        if let Some(unexpected) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(invalid_params(format!(
                "{method} has no {unexpected} parameter; it takes {}",
                allowed.join(", ")
            )));
        }
    }
    Ok(())
}

/// The window this call asks for, or `None` when it asks for none.
///
/// Three ways to get `None`, and all three are the same answer to the client:
/// no `hold` (which is what every CLI path does), `hold: false`, and
/// `send_hold_secs = 0`, the opt-out #0090 shipped. `what` is only consulted
/// when a window is really going to be armed, so a plain send pays no scan.
fn hold_plan(
    params: &Value,
    email: &EmailSettings,
    batch: bool,
    what: impl FnOnce() -> Option<(String, String)>,
) -> Result<Option<HoldPlan>, RpcError> {
    let asked = match params.get("hold") {
        None | Some(Value::Null) => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| invalid_params("hold is a boolean; the window is the daemon's"))?,
    };
    if !asked || email.send_hold_secs == 0 {
        return Ok(None);
    }
    Ok(what().map(|(draft_id, subject)| HoldPlan {
        hold_secs: email.send_hold_secs,
        draft_id,
        subject,
        batch,
    }))
}

/// The approved drafts of `account` in listing order, whose first is the one
/// a batch's countdown names.
fn approved_rows(account: &str) -> impl Iterator<Item = DraftRow> {
    crate::store::drafts::index_dir(&crate::config::drafts_dir(account))
        .0
        .into_iter()
        .filter(|row| row.status == "approved")
}

/// An optional string parameter, absent when null.
fn optional(params: &Value, name: &str) -> Option<String> {
    params.get(name).and_then(Value::as_str).map(str::to_string)
}

/// `send.invite`'s `sequence`: absent or null for a new invitation, else the
/// `SEQUENCE` an update goes out with, a whole number that fits a `u32`.
fn invite_sequence(params: &Value) -> Result<Option<u32>, RpcError> {
    match params.get("sequence") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| {
                invalid_params(format!(
                    "`sequence` is a whole number from 0 to {}, not {value}",
                    u32::MAX
                ))
            }),
    }
}

/// `send.invite`'s `all_day`: absent or null for no check, else `true` to
/// insist on bare dates or `false`, as `event.create` takes it.
fn invite_all_day(params: &Value) -> Result<Option<bool>, RpcError> {
    match params.get("all_day") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(all_day)) => Ok(Some(*all_day)),
        Some(value) => Err(invalid_params(format!(
            "`all_day` is true or false, not {value}"
        ))),
    }
}

/// A selector naming another account is refused rather than sent from the wrong
/// transport: the account and the selector are both on the wire and they have to
/// agree.
fn bound_to(selector: &str, account: &AccountConfig) -> Result<(), RpcError> {
    let parts = crate::selector::parse(selector).map_err(|e| invalid_params(format!("{e:#}")))?;
    match parts.account {
        Some(named) if named != account.name => Err(invalid_params(format!(
            "selector names account '{named}', but this send is bound to '{}'",
            account.name
        ))),
        _ => Ok(()),
    }
}

/// The row `row_id` names, or the sentence `mp outbox` has always refused with.
///
/// A row the user discarded already is refused too: one that stays only to
/// file its copy in Sent, which no listing shows, is neither discarded nor
/// retried ([`outbox::discarded_refusal`]), and no discarded row is retried
/// ([`outbox::retry_refusal`], PERSO-304).
fn existing_row(
    account: &str,
    params: &Value,
    retry: bool,
) -> Result<crate::outbox::OutboxRow, RpcError> {
    let id = params
        .get("row_id")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid_params("row_id is a required integer parameter"))?;
    let missing = || invalid_params(format!("no outbox row {id}"));
    let path = crate::config::store_path(account);
    if !path.exists() {
        return Err(missing());
    }
    let store = crate::store::Store::open(&path).map_err(|e| server_error(account, &e))?;
    let row = outbox::load(&store, id)
        .map_err(|e| server_error(account, &e))?
        .filter(|row| row.account == account)
        .ok_or_else(missing)?;
    let refusal = if retry {
        outbox::retry_refusal(&row)
    } else {
        outbox::discarded_refusal(&row)
    };
    match refusal {
        Some(refusal) => Err(invalid_params(refusal)),
        None => Ok(row),
    }
}

/// Whether a retry can do anything with this row: see the module docs.
fn retryable(row: &crate::outbox::OutboxRow) -> bool {
    match row.state {
        OutboxState::Failed => true,
        OutboxState::SentPendingAppend => row.attempts > 0,
        OutboxState::PendingSend | OutboxState::Done => false,
    }
}

// ---------------------------------------------------------------------------
// The outbox reads and the one write
// ---------------------------------------------------------------------------

/// [`listing`] on the blocking pool: it borrows the account's read pool,
/// which may wait.
async fn listing_off_thread(account: String) -> Result<OutboxListing, RpcError> {
    super::read_off_thread("send.outbox_list", move || listing(&account)).await
}

/// The unfinished rows of one account, with everything the listing renders.
fn listing(account: &str) -> Result<OutboxListing, RpcError> {
    let path = crate::config::store_path(account);
    if !path.exists() {
        return Ok(OutboxListing {
            account: account.to_string(),
            ever_used: false,
            rows: Vec::new(),
            counts: OutboxCounts::default(),
        });
    }
    let store = super::read_store(account)?;
    let blobs = crate::store::BlobStore::for_account(account);
    listing_in(&store, &blobs, account)
}

/// [`listing`] against an open store.
fn listing_in(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &str,
) -> Result<OutboxListing, RpcError> {
    let rows = outbox::unfinished_rows(store, account).map_err(|e| server_error(account, &e))?;
    let counts = outbox::counts(store, account).map_err(|e| server_error(account, &e))?;
    Ok(OutboxListing {
        account: account.to_string(),
        ever_used: true,
        rows: rows
            .iter()
            .map(|row| listed_row(row, keeps_version(blobs, account, row)))
            .collect(),
        counts: OutboxCounts {
            open: counts.open,
            failed: counts.failed,
            partial: counts.partial,
        },
    })
}

/// Whether a discard of `row` keeps its invitation version
/// ([`outbox::discard_keeps_version`]); a row whose bytes cannot be read
/// says it does not, logged, rather than fail the whole listing.
fn keeps_version(
    blobs: &crate::store::BlobStore,
    account: &str,
    row: &crate::outbox::OutboxRow,
) -> bool {
    outbox::discard_keeps_version(blobs, row).unwrap_or_else(|e| {
        log::warn!("[outbox] {account}: {e:#}; listing it as a row a discard keeps nothing of");
        false
    })
}

/// One row as the listing carries it, `discard_keeps_version` as
/// [`outbox::discard_keeps_version`] read it from the row's bytes.
fn listed_row(row: &crate::outbox::OutboxRow, discard_keeps_version: bool) -> OutboxRow {
    OutboxRow {
        id: row.id,
        state: row.state.as_str().to_string(),
        partial: row.is_partial(),
        never_submitted: row.state == OutboxState::PendingSend
            && row.submission_started_at.is_none(),
        message_id: row.message_id.clone(),
        target_mailbox: row.target_mailbox.clone(),
        updated: row.updated,
        last_error: row.last_error.clone(),
        rejected: row
            .envelope
            .as_ref()
            .map(|envelope| envelope.rejected.clone())
            .unwrap_or_default(),
        outstanding: row
            .envelope
            .as_ref()
            .map(|envelope| {
                envelope
                    .outstanding()
                    .into_iter()
                    .map(|(address, _)| address)
                    .collect()
            })
            .unwrap_or_default(),
        may_be_delivered: row.may_be_delivered(),
        discarded: row.is_discarded(),
        discard_keeps_version,
        retry_at: row.retry_at(),
        retry_until: row.retry_until(),
        retry_stopped: row.retry_stopped(),
        draft_note: row.draft_note().map(str::to_string),
        withdrawn: row.is_withdrawn(),
    }
}

/// What a discard did: its answer, and whether it filed the invitation
/// version the row carried ([`outbox::discard`]), which changed the agenda.
#[derive(Debug)]
pub(crate) struct Discarded {
    pub answer: Value,
    pub kept_version: bool,
}

/// `send.outbox_discard`: one row, one transaction, and the message-id in the
/// answer so the client can name what it dropped without having listed first.
fn discard(account: &str, graph: bool, row_id: i64) -> Result<Discarded, RpcError> {
    let store = crate::store::Store::open(crate::config::store_path(account))
        .map_err(|e| server_error(account, &e))?;
    let blobs = crate::store::BlobStore::for_account(account);
    discard_in(&store, &blobs, account, graph, row_id)
}

/// [`discard`] against an open store.
///
/// On a Graph account a row that is not `done` may have left a draft on the
/// server (#0063 review). The same transaction records a server cleanup
/// naming it ([`outbox::discard_graph`]), which the next Graph resume carries
/// out, so the discard needs no network, works offline, and leaves nothing on
/// the server that nothing names. A row a send or a resume in this process is
/// working on is refused: that send may be about to create the draft the
/// cleanup is meant to find, or be inside the session whose verdict needs the
/// row. A draft-less send (an invite, an RSVP) holds no admission key, so the
/// row's [`outbox::LiveSubmission`] slot is taken too (PERSO-280).
pub(crate) fn discard_in(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &str,
    graph: bool,
    row_id: i64,
) -> Result<Discarded, RpcError> {
    let Some(row) = outbox::load(store, row_id).map_err(|e| server_error(account, &e))? else {
        return Err(invalid_params(format!("no outbox row {row_id}")));
    };
    let in_flight = || {
        invalid_params(format!(
            "outbox row {row_id} is being sent right now; discard it once that send has \
             finished"
        ))
    };
    let Some(_slot) = crate::send::SendAdmission::claim_row(account, &row) else {
        return Err(in_flight());
    };
    let Some(_live) = outbox::LiveSubmission::claim(store, row_id) else {
        return Err(in_flight());
    };
    let discarded = if graph {
        outbox::discard_graph(store, blobs, row_id)
    } else {
        outbox::discard(store, blobs, row_id)
    };
    let kept_version = discarded.map_err(|e| server_error(account, &e))?;
    Ok(Discarded {
        answer: json!({
            "discarded": true,
            "row_id": row_id,
            "message_id": row.message_id,
        }),
        kept_version,
    })
}

// ---------------------------------------------------------------------------
// The operations
// ---------------------------------------------------------------------------

/// One retry per account at a time, so two operators cannot re-arm and submit
/// the same row under each other's feet. The APPEND is guarded by the account's
/// engine lock either way (#0116); this is about the submission.
fn account_lock(account: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        locks
            .entry(account.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

/// How many retries are admitted but not finished, per account.
static RETRIES: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether a retry for `account` has been admitted and has not finished.
fn retry_running(account: &str) -> bool {
    RETRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(account)
        .is_some_and(|count| *count > 0)
}

/// A retry's admission, released however the operation ends.
struct RetryTicket(String);

impl RetryTicket {
    fn take(account: &str) -> RetryTicket {
        *RETRIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(account.to_string())
            .or_insert(0) += 1;
        RetryTicket(account.to_string())
    }
}

impl Drop for RetryTicket {
    fn drop(&mut self) {
        let mut retries = RETRIES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = retries.get_mut(&self.0) {
            *count = count.saturating_sub(1);
        }
    }
}

/// Run one operation to its terminal state, then ask its account's runtime for
/// a drain ([`drain_after_send`]).
async fn run(
    work: Work,
    handle: OperationHandle,
    runtimes: Arc<crate::daemon::server::RuntimeTable>,
) {
    let account = work.account().to_string();
    perform(work, handle, &runtimes).await;
    drain_after_send(&runtimes, &account);
}

/// The runtime whose turn a send of the draft at `path` holds, when the draft
/// is one the mirror pushed ([`crate::draft_mirror::send_guard`]): its claim
/// of the server copy and its submission then run with no drain or reconcile
/// of this account between them. `None` for every other send, which holds
/// nothing.
///
/// A file that lost its `server_message_id` gets it back from its row first
/// (PERSO-192), so the draft is still seen as pushed; a restore that fails is
/// reported by [`send_one`], which runs it again and refuses the send.
fn guarded_runtime(
    runtimes: &crate::daemon::server::RuntimeTable,
    account: &AccountConfig,
    path: &std::path::Path,
) -> Option<Arc<crate::daemon::runtime::account::AccountRuntime>> {
    if let Err(e) = crate::draft_mirror::send_guard::restore_link_for_send(account, path) {
        log::debug!(
            "[drafts] {}: restore before the send turn: {e:#}",
            account.name
        );
    }
    let draft = crate::draft::parse_email_draft(path).ok()?;
    crate::draft_mirror::send_guard::guards(account, &draft)
        .then(|| runtimes.get(&account.name))
        .flatten()
}

/// Run the drafts reconcile of `runtime`'s account in the background when
/// `sent` is a send the guard refused because the draft's server copy changed
/// since the last sync ([`crate::draft_mirror::send_guard::changed_elsewhere`],
/// PERSO-182), so the change is pulled into the draft the user is told to
/// review. Called once the send's turn is released, since the reconcile takes
/// that turn.
fn pull_after_refusal<T>(
    runtime: Option<Arc<crate::daemon::runtime::account::AccountRuntime>>,
    sent: &anyhow::Result<T>,
) {
    let refused = sent
        .as_ref()
        .is_err_and(crate::draft_mirror::send_guard::changed_elsewhere);
    if let (true, Some(runtime)) = (refused, runtime) {
        tokio::spawn(async move {
            runtime.reconcile_drafts().await;
        });
    }
}

/// Ask `account`'s runtime for a drain once a send operation has ended.
///
/// A send queues server work beside the message: the delete of the draft's
/// copy in the server Drafts folder once every recipient has it (#0143), and
/// the `\Answered` flag on the message it replies to. Neither is a mutation
/// that asks for a drain itself, so without this both waited for the
/// account's next sync tick, up to `imap.sync_interval_secs` later, and the
/// sent draft sat in Outlook's Drafts meanwhile. Asked whatever the outcome:
/// a drain with nothing queued costs one `COUNT`.
fn drain_after_send(runtimes: &crate::daemon::server::RuntimeTable, account: &str) {
    if let Some(runtime) = runtimes.get(account) {
        runtime.request_drain();
    }
}

/// What every send the user started does first, whichever method started it
/// (`send.*`, `calendar.rsvp`, `event.respond`): it asks the server again
/// about a login whose refusal it still holds (PERSO-296), since the user may
/// have fixed the account on the server's side, and one login per send is
/// nowhere near a lockout. It runs when the send does, after any hold.
pub(super) fn user_started_send(account: &AccountConfig) {
    if let Some(login) = crate::login_gate::Login::of_send(account) {
        crate::login_gate::forget(&login);
    }
}

/// The operation itself, to its terminal state.
async fn perform(
    work: Work,
    handle: OperationHandle,
    runtimes: &crate::daemon::server::RuntimeTable,
) {
    handle.set_running();
    user_started_send(work.config());
    match work {
        Work::Draft {
            account,
            row,
            admitted,
            email,
            secrets,
        } => {
            if let Err(e) = super::open_secrets(&account.name, secrets) {
                return handle.fail(DomainError::from(e));
            }
            let name = account.name.clone();
            let selector = crate::selector::Selector::for_draft(&name, &row.id).to_string();
            let runtime = guarded_runtime(runtimes, &account, &row.path);
            let _turn = match &runtime {
                Some(runtime) => runtime.send_turn().await,
                None => None,
            };
            let sent = off_thread("the send", move || async move {
                send_one(&account, &row.path, admitted.as_ref(), &email).await
            })
            .await
            .and_then(|inner| inner);
            drop(_turn);
            pull_after_refusal(runtime, &sent);
            match sent {
                Ok((outcome, contacts)) => {
                    announce_contacts(&handle, &name, contacts);
                    handle.succeed(value_or_fail(
                        "send.draft",
                        &SendOutcome {
                            selector: Some(selector),
                            ..outcome
                        },
                    ))
                }
                Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
            }
        }
        Work::Approved {
            account,
            admitted,
            email,
            secrets,
        } => {
            if let Err(e) = super::open_secrets(&account.name, secrets) {
                return handle.fail(DomainError::from(e));
            }
            let outcome = send_approved(account, admitted, email, &handle, runtimes).await;
            handle.succeed(value_or_fail("send.approved", &outcome));
        }
        Work::Invite {
            account,
            plan,
            request,
            signature,
            email,
            secrets,
        } => {
            if let Err(e) = super::open_secrets(&account.name, secrets) {
                return handle.fail(DomainError::from(e));
            }
            let token = handle.token.clone();
            let name = account.name.clone();
            let sent = off_thread("the invitation", move || async move {
                let id = request.as_ref();
                send_invite(&account, &plan, id, signature.as_deref(), &email, &token).await
            })
            .await
            .and_then(|inner| inner);
            match sent {
                // Cancelled at the commit point: nothing went out, and the
                // registry has already settled the operation.
                Ok(None) => {}
                Ok(Some((outcome, contacts))) => {
                    announce_contacts(&handle, &name, contacts);
                    handle.succeed(value_or_fail("send.invite", &outcome))
                }
                Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
            }
        }
        Work::Retry {
            account,
            row_id,
            secrets,
        } => {
            let _ticket = RetryTicket::take(&account.name);
            if let Err(e) = super::open_secrets(&account.name, secrets) {
                return handle.fail(DomainError::from(e));
            }
            let lock = account_lock(&account.name);
            let _held = lock.lock().await;
            let name = account.name.clone();
            // The retry reconciles the mirrored drafts before it submits, which
            // no drain or tick of the account may do beside it.
            let runtime = crate::draft_mirror::mirror_enabled(&account)
                .then(|| runtimes.get(&name))
                .flatten();
            let _turn = match &runtime {
                Some(runtime) => runtime.send_turn().await,
                None => None,
            };
            let done = off_thread("the outbox retry", move || async move {
                let outcome = retry_row(&account, row_id).await?;
                // What the retry delivered is counted now, as a live send's
                // recipients are (PERSO-237).
                let contacts = crate::contacts::hooks::bump_owed_sends(&account);
                Ok((outcome, contacts))
            })
            .await
            .and_then(|inner| inner);
            match done {
                Ok((outcome, contacts)) => {
                    announce_contacts(&handle, &name, contacts);
                    handle.succeed(value_or_fail("send.outbox_retry", &outcome))
                }
                Err(e) => handle.fail(DomainError::invalid_params(format!("{e:#}"))),
            }
        }
    }
}

/// One outcome as its `result`, or the operation failing on a payload that
/// would not serialise (which is a bug here, not a bad request).
fn value_or_fail<T: Serialize>(method: &str, outcome: &T) -> Value {
    serde_json::to_value(outcome).unwrap_or_else(|e| {
        log::error!("[{method}] could not serialise its outcome: {e}");
        Value::Null
    })
}

/// A payload as JSON, refused as an internal error when it will not serialise.
fn to_value<T: Serialize>(method: &str, payload: &T) -> Result<Value, RpcError> {
    serde_json::to_value(payload)
        .map_err(|e| internal(format!("{method} could not serialise its answer: {e}")))
}

/// `contact.changed` for an index a send bumped, beside the operation's own
/// events.
fn announce_contacts(handle: &OperationHandle, account: &str, contacts: Option<usize>) {
    if let Some(contacts) = contacts {
        handle.announce(super::contact::contact_changed(account, contacts));
    }
}

/// One draft, built, submitted and retired, and how many contacts the index
/// holds when the send bumped its recipients into it.
async fn send_one(
    account: &AccountConfig,
    path: &std::path::Path,
    admitted: Option<&Admitted>,
    email: &EmailSettings,
) -> anyhow::Result<(SendOutcome, Option<usize>)> {
    crate::draft_mirror::send_guard::restore_link_for_send(account, path)?;
    let draft = crate::draft::parse_email_draft(path)?;
    if let Some(admitted) = admitted {
        admitted.check(&draft)?;
    }
    crate::draft::validate_draft(&draft)?;
    let ctx = context_for(account, email)?;
    // A draft the mirror pushed may be approved on the other machine too: its
    // server copy is claimed first, and a send that cannot claim it, or finds
    // it gone, sends nothing (#0143).
    crate::draft_mirror::send_guard::guard_send(account, &draft).await?;
    let sent = crate::send::send_draft(&draft, &ctx).await?;
    let mut outcome = outcome_of(account, None, &sent.report, sent.settle_error);
    outcome.message_id = sent.message_id;
    Ok((outcome, sent.contacts))
}

/// The transport one account sends through, fake included.
fn context_for(
    account: &AccountConfig,
    email: &EmailSettings,
) -> anyhow::Result<crate::send::SendContext> {
    let is_graph = account.auth_method == AuthMethod::Graph;
    Ok(crate::send::SendContext {
        graph: is_graph
            .then(|| crate::config::GraphConfig::load(account))
            .transpose()?,
        smtp: (!is_graph).then(|| SmtpConfig::load(account)).transpose()?,
        account: account.clone(),
        email_settings: email.clone(),
        // The signature is already in the draft body (#0099).
        signature: None,
    })
}

/// One send's report as the payload a client renders. `message_id` is the
/// caller's to fill, since the report does not carry the built message.
fn outcome_of(
    account: &AccountConfig,
    selector: Option<String>,
    report: &crate::send::SendReport,
    settle_error: Option<anyhow::Error>,
) -> SendOutcome {
    let files_copy = crate::config::appends_to_sent(account);
    SendOutcome {
        account: account.name.clone(),
        selector,
        message_id: String::new(),
        status_line: report.status_line(),
        recipients: report
            .send_result
            .results
            .iter()
            .map(|result| RecipientOutcome {
                address: result.address.clone(),
                role: result.role.to_string(),
                delivered: result.success,
                error: result.error.clone(),
                nothing_sent: result.verdict == crate::send::RecipientVerdict::Unreached,
            })
            .collect(),
        sent_copy: match (files_copy, report.state) {
            (false, _) => SentCopy::NotRequested,
            (true, Some(OutboxState::Done)) => SentCopy::Filed,
            (true, _) => SentCopy::Pending,
        },
        settle_error: settle_error.map(|e| format!("{e}")),
        retry_until: retry_until(account, report),
    }
}

/// Until when the outbox sends the row of `report` again on its own, read
/// from the row ([`outbox::OutboxRow::retry_until`]): a send that never
/// reached the server is retried by the drains for a day (PERSO-330).
/// `None` for every other send, and when the row cannot be read, which
/// then reads as the send it was before.
fn retry_until(account: &AccountConfig, report: &crate::send::SendReport) -> Option<i64> {
    let row_id = report.row_id?;
    if report.state != Some(OutboxState::PendingSend) {
        return None;
    }
    let store = crate::store::Store::open(crate::config::store_path(&account.name)).ok()?;
    outbox::load(&store, row_id).ok()??.retry_until()
}

/// `send.approved`: every approved draft of one account, in listing order, with
/// two progress reports each so a batch of nine is visible while it runs:
/// phase `draft` with the draft's selector before it is sent, and phase
/// `draft_done` with its `SendOutcome` once it was.
///
/// A held batch is the drafts its countdown began with. One that could not be
/// read then, or was approved since, has nothing to be compared with and is
/// refused.
async fn send_approved(
    account: AccountConfig,
    mut admitted: Option<HashMap<String, Admitted>>,
    email: EmailSettings,
    handle: &OperationHandle,
    runtimes: &crate::daemon::server::RuntimeTable,
) -> ApprovedOutcome {
    let name = account.name.clone();
    let rows: Vec<DraftRow> = approved_rows(&name).collect();

    let total = rows.len() as u64;
    let mut outcome = ApprovedOutcome {
        account: name.clone(),
        results: Vec::new(),
        sent: 0,
        failed: 0,
    };
    for (index, row) in rows.into_iter().enumerate() {
        let selector = crate::selector::Selector::for_draft(&name, &row.id).to_string();
        handle.report(Progress {
            phase: "draft".to_string(),
            done: index as u64,
            total: Some(total),
            message: Some(selector.clone()),
            outcome: None,
        });
        let runtime = guarded_runtime(runtimes, &account, &row.path);
        let _turn = match &runtime {
            Some(runtime) => runtime.send_turn().await,
            None => None,
        };
        let account = account.clone();
        let email = email.clone();
        let admitted = admitted.as_mut().map(|batch| batch.remove(&row.id));
        let sent = off_thread("the batch send", move || async move {
            if let Some(None) = admitted {
                anyhow::bail!(
                    "not sent, because the draft could not be read or was not approved when the \
                     countdown began; send it again"
                );
            }
            send_one(&account, &row.path, admitted.flatten().as_ref(), &email).await
        })
        .await
        .and_then(|inner| inner);
        drop(_turn);
        pull_after_refusal(runtime, &sent);
        let result = match sent {
            Ok((result, contacts)) => {
                announce_contacts(handle, &name, contacts);
                SendOutcome {
                    selector: Some(selector),
                    ..result
                }
            }
            // A draft that could not be sent is one line of the batch and not
            // the end of it: the loop keeps going, exactly as it always has.
            Err(e) => SendOutcome {
                account: name.clone(),
                selector: Some(selector),
                message_id: String::new(),
                status_line: format!("{e:#}"),
                recipients: Vec::new(),
                sent_copy: SentCopy::NotRequested,
                settle_error: None,
                retry_until: None,
            },
        };
        if result.recipients.iter().any(|r| r.delivered) {
            outcome.sent += 1;
        } else {
            outcome.failed += 1;
        }
        // The draft's own result as it settles, a failure included, so a
        // client prints the batch as it goes rather than at the end
        // (PERSO-223). The data and no wording: the client renders it with the
        // formatter it uses for the settled answer, so a daemon and a client
        // of two versions cannot print a batch in two wordings.
        handle.report(Progress {
            phase: "draft_done".to_string(),
            done: index as u64 + 1,
            total: Some(total),
            message: None,
            outcome: Some(result.clone()),
        });
        outcome.results.push(result);
    }
    // One refresh for the whole batch rather than one per draft, which is what
    // `mp draft send-approved` has always paid.
    if let Err(e) = crate::store::drafts::refresh_account(&name) {
        log::warn!("could not refresh the drafts index of {name}: {e:#}");
    }
    outcome
}

/// The client's id for one invitation (`request_id`), and what the request
/// under it says.
///
/// The outbox row keeps both, the id as its draft key and the content as its
/// draft hash, so a second request with the id finds the first one's row, after
/// a restart too.
struct InviteId {
    key: String,
    content: String,
}

impl InviteId {
    /// `None` for a client that sends no id, whose every request is an
    /// invitation of its own.
    fn read(params: &Value) -> Result<Option<InviteId>, RpcError> {
        let id = match params.get("request_id") {
            None | Some(Value::Null) => return Ok(None),
            Some(value) => value
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    invalid_params(format!("`request_id` is a text of its own, not {value}"))
                })?,
        };
        Ok(Some(InviteId {
            key: format!("invite:{id}"),
            content: Self::content_of(params),
        }))
    }

    /// The hash of what the invitation says: every parameter but the ids and
    /// the account, blanks around a value and fields left empty aside.
    fn content_of(params: &Value) -> String {
        use sha2::{Digest, Sha256};
        let said: std::collections::BTreeMap<&str, Value> = params
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| !matches!(name.as_str(), "account" | "request_id" | "uid"))
            .filter_map(|(name, value)| {
                let value = match value {
                    Value::Null | Value::Bool(false) => return None,
                    Value::String(text) if text.trim().is_empty() => return None,
                    Value::String(text) => text.trim().into(),
                    other => other.clone(),
                };
                Some((name.as_str(), value))
            })
            .collect();
        format!("{:x}", Sha256::digest(json!(said).to_string()))
    }

    /// The outbox row the first request with this id left; an error when that
    /// request said something else.
    ///
    /// A row that ended with proof that nobody has the message is no first try:
    /// the invitation is sent now, with whatever the user corrected. An outbox
    /// that cannot be read is an error too: the invitation may have been sent.
    fn first_try(&self, account: &str) -> anyhow::Result<Option<outbox::OutboxRow>> {
        let row = crate::store::Store::open(crate::config::store_path(account))
            .and_then(|store| outbox::newest_for_draft(&store, account, &self.key));
        let row = row.map_err(|e| {
            log::warn!("[outbox] {account}: looking for {}: {e:#}", self.key);
            anyhow::anyhow!(
                "the invitation was not sent now, because the outbox cannot be read to see \
                 whether it was sent before; try again"
            )
        })?;
        let Some(row) = row else {
            return Ok(None);
        };
        let envelope = row.envelope.as_ref();
        let reached_nobody = row.state == OutboxState::Failed
            && !row.may_be_delivered()
            && envelope.is_some_and(|envelope| envelope.delivered.is_empty());
        if reached_nobody {
            return Ok(None);
        }
        if envelope.and_then(|envelope| envelope.draft_hash.as_deref()) == Some(&self.content) {
            return Ok(Some(row));
        }
        let first = match row.state {
            OutboxState::PendingSend => "waits in the outbox to be sent",
            OutboxState::Failed => "may already have been sent (see `mp outbox list`)",
            OutboxState::Done | OutboxState::SentPendingAppend => "was already sent",
        };
        anyhow::bail!(
            "this invitation {first} as it was before you changed it, and the change is not \
             sent; to send the changed one as well, open a new invitation"
        )
    }
}

/// `send.invite`: the `VEVENT`, the iMIP MIME tree and the durable submission,
/// or `None` when the token was shut before the submission.
///
/// A repeat of `request` sends nothing and answers what the first one did, once
/// that one has settled.
async fn send_invite(
    account: &AccountConfig,
    plan: &crate::invite::InvitePlan,
    request: Option<&InviteId>,
    signature: Option<&str>,
    email: &EmailSettings,
    token: &CancelToken,
) -> anyhow::Result<Option<(SendOutcome, Option<usize>)>> {
    let sending = request.map(|id| super::request_lock(&id.key));
    let _turn = match &sending {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };
    if let Some(row) = request
        .map(|id| id.first_try(&account.name))
        .transpose()?
        .flatten()
    {
        let mut outcome = outcome_of(account, None, &crate::send::SendReport::of_row(&row), None);
        outcome.message_id = row.message_id.clone();
        return Ok(Some((outcome, None)));
    }
    let message = crate::invite::ItipMessage {
        subject: plan.subject.clone(),
        to: plan.to_field.clone(),
        cc: plan.cc_field.clone(),
        body: plan.body.clone(),
        ics: crate::invite::build_invite_ics(&plan.spec)?,
    };
    let smtp = SmtpConfig::load(account)?;
    let mut built =
        crate::invite::itip_built(account, &smtp.default_from, email, signature, &message)?;
    if let Some(id) = request {
        built.draft_key = Some(id.key.clone());
        built.draft_hash = Some(id.content.clone());
    }
    if !commit_point("send.invite", token).await {
        return Ok(None);
    }
    let report = crate::send::send_durably(&built, account, &smtp).await?;
    let contacts = if report.send_result.any_succeeded() {
        crate::contacts::hooks::bump_owed_sends(account)
    } else {
        None
    };
    let mut outcome = outcome_of(account, None, &report, None);
    outcome.message_id = built.message_id.clone();
    Ok(Some((outcome, contacts)))
}

/// One retry: re-arm what can be re-armed, submit what was never submitted, and
/// drive the outstanding APPENDs against the operator's own clock.
async fn retry_row(account: &AccountConfig, row_id: i64) -> anyhow::Result<OutboxRetryOutcome> {
    let path = crate::config::store_path(&account.name);
    let store = crate::store::Store::open(&path)?;
    let row =
        outbox::load(&store, row_id)?.ok_or_else(|| anyhow::anyhow!("no outbox row {row_id}"))?;
    match row.state {
        OutboxState::Failed => outbox::retry(&store, row_id)?,
        // The APPEND was attempted and did not land: re-drive it, behind the
        // Message-ID search the attempt counter arms.
        OutboxState::SentPendingAppend if row.attempts > 0 => {}
        state => {
            anyhow::bail!("outbox row {row_id} is {state}, and only a failed row can be retried")
        }
    }
    // The store is reopened by the resume path, so this handle goes first.
    drop(store);

    // The operator named one row and means now, so the drain does not wait out
    // the backoff a failed attempt armed.
    let now = outbox::unix_now() + outbox::BACKOFF_MAX_SECS;
    let result = crate::send::resume_outbox_at(account, now).await;

    let store = crate::store::Store::open(&path)?;
    let row = outbox::load(&store, row_id)?;
    Ok(OutboxRetryOutcome {
        row_id,
        state: row.as_ref().map(|row| row.state.as_str().to_string()),
        completed: result.completed,
        deduped: result.deduped,
        partial: row.is_some_and(|row| row.is_partial()),
    })
}

#[cfg(test)]
mod tests {
    /// `send.outbox_list` reads the outbox through the runtime's read pool:
    /// once warm, a call opens no store and prepares no statement.
    #[test]
    fn the_outbox_listing_borrows_the_pool_and_prepares_nothing() {
        let _alice = super::super::pooled::alice();
        let counts = super::super::pooled::second_run(|| listing("alice").unwrap());
        assert_eq!(
            counts,
            (0, 0),
            "(opens, prepares) of a warm send.outbox_list"
        );
    }

    /// `send.outbox_list` waits for a busy pool on the blocking pool: another
    /// task of the runtime runs meanwhile, and the listing still answers the
    /// busy pool's `-32603`.
    #[test]
    fn the_outbox_listing_waits_for_a_busy_pool_off_the_runtime_thread() {
        use super::super::pooled;
        let (ran, answer) = pooled::while_busy(|| async {
            let method = super::SendMethod {
                spec: super::MethodSpec::new("send.outbox_list", super::MethodKind::Query, 1),
                config: pooled::config(vec![super::AccountConfig {
                    name: "alice".to_string(),
                    ..Default::default()
                }]),
                canonical: pooled::canonical(),
                operations: std::sync::Arc::new(super::OperationRegistry::new()),
                holds: std::sync::Arc::new(super::super::super::hold::HoldScheduler::new()),
                runtimes: std::sync::Arc::default(),
            };
            method
                .call(
                    &pooled::ctx(),
                    serde_json::json!({"account": "alice"}),
                    super::CancelToken::new(),
                )
                .await
                .map(|_| ())
        });
        assert!(
            ran,
            "send.outbox_list held the runtime's thread while it waited"
        );
        assert_eq!(answer.map_err(|e| e.code()), Err(-32603));
    }

    use super::super::super::dispatch::CancelScope;
    use super::*;

    /// A `done` row with a note is a partial delivery, except a discarded
    /// one whose copy was given up, whose note is about that copy.
    #[test]
    fn a_given_up_discard_is_listed_with_its_note_and_never_as_partial() {
        let row = |discarded: Option<i64>| crate::outbox::OutboxRow {
            id: 7,
            account: "work".into(),
            target_mailbox: Some("Sent".into()),
            message_id: "<m@x>".into(),
            raw_blob: crate::store::blobs::BlobHash::parse(&"a".repeat(64)).unwrap(),
            state: OutboxState::Done,
            attempts: 3,
            last_error: Some("the note".into()),
            appended_uid: None,
            created: 0,
            updated: 0,
            submission_started_at: None,
            envelope: Some(crate::outbox::Envelope {
                discarded,
                ..Default::default()
            }),
        };
        assert!(listed_row(&row(None), false).partial);
        let given_up = listed_row(&row(Some(1)), false);
        assert!(!given_up.partial);
        assert_eq!(given_up.last_error.as_deref(), Some("the note"));
    }

    /// A failed row whose draft was edited says whether the message was
    /// withdrawn unsent or some recipients have the text from before the edit:
    /// both carry a note, and only the first is refused by a retry.
    #[test]
    fn a_failed_row_says_whether_it_was_withdrawn_or_its_earlier_text_went_out() {
        let listed = |envelope: outbox::Envelope| {
            listed_row(
                &outbox::OutboxRow {
                    id: 7,
                    account: "work".into(),
                    target_mailbox: Some("Sent".into()),
                    message_id: "<m@x>".into(),
                    raw_blob: crate::store::blobs::BlobHash::parse(&"a".repeat(64)).unwrap(),
                    state: OutboxState::Failed,
                    attempts: 1,
                    last_error: Some("the reason".into()),
                    appended_uid: None,
                    created: 0,
                    updated: 0,
                    submission_started_at: None,
                    envelope: Some(envelope),
                },
                false,
            )
        };
        let withdrawn = listed(outbox::Envelope {
            withdrawn: Some(1),
            ..Default::default()
        });
        assert!(withdrawn.withdrawn);
        assert_eq!(withdrawn.draft_note.as_deref(), Some(outbox::WITHDRAWN));
        let reached = listed(outbox::Envelope {
            delivered: vec!["bob@example.com".into()],
            draft_kept: Some(1),
            ..Default::default()
        });
        assert!(!reached.withdrawn);
        assert_eq!(reached.draft_note.as_deref(), Some(outbox::DRAFT_KEPT));
    }

    /// PERSO-308: a listed row says whether the user discarded it already,
    /// which a retry refuses, and whether a discard keeps the invitation
    /// version it carries: a sent invitation's does, a plain mail's not.
    #[test]
    fn a_listed_row_says_whether_it_was_discarded_and_what_a_discard_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        let envelope = outbox::Envelope {
            from: "alice@example.com".to_string(),
            recipients: vec![(
                "bob@example.com".to_string(),
                crate::send::RecipientRole::To,
            )],
            ..Default::default()
        };
        let sent = |message_id: &str, raw: &[u8]| {
            let id = outbox::enqueue(
                &store,
                &blobs,
                "acct",
                Some("Sent"),
                message_id,
                raw,
                &envelope,
            )
            .unwrap();
            outbox::record_submission(&store, &blobs, id, &outbox::SubmitOutcome::Accepted)
                .unwrap();
            id
        };
        let invitation = sent(
            "<invite@example.com>",
            b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Review\r\n\
              Message-ID: <invite@example.com>\r\nMIME-Version: 1.0\r\n\
              Content-Type: text/calendar; method=REQUEST; charset=UTF-8\r\n\r\n\
              BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nMETHOD:REQUEST\r\n\
              BEGIN:VEVENT\r\nUID:review@example.com\r\nSEQUENCE:1\r\n\
              DTSTAMP:20240101T120000Z\r\nDTSTART:20240110T090000Z\r\n\
              ORGANIZER:mailto:alice@example.com\r\nATTENDEE:mailto:bob@example.com\r\n\
              END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        let plain = sent(
            "<plain@example.com>",
            b"From: alice@example.com\r\nTo: bob@example.com\r\n\
              Message-ID: <plain@example.com>\r\nSubject: hi\r\n\r\nbody\r\n",
        );
        let listed = listing_in(&store, &blobs, "acct").unwrap();
        let row = |id: i64| listed.rows.iter().find(|row| row.id == id).unwrap();
        assert!(row(invitation).discard_keeps_version);
        assert!(!row(plain).discard_keeps_version);
        assert!(!row(invitation).discarded && !row(plain).discarded);

        let mut discarded = outbox::load(&store, plain).unwrap().unwrap();
        discarded.state = OutboxState::Failed;
        discarded.envelope.as_mut().unwrap().discarded = Some(1);
        assert!(listed_row(&discarded, false).discarded);
    }

    /// PERSO-330: the listing carries the outbox's own answer to whether a
    /// retry may deliver the row twice, read from its recorded verdicts.
    #[test]
    fn a_listed_row_says_whether_a_retry_may_deliver_it_twice() {
        let row = |unsent: Vec<String>| crate::outbox::OutboxRow {
            id: 8,
            account: "work".into(),
            target_mailbox: Some("Sent".into()),
            message_id: "<m@x>".into(),
            raw_blob: crate::store::blobs::BlobHash::parse(&"a".repeat(64)).unwrap(),
            state: OutboxState::Failed,
            attempts: 0,
            last_error: Some("no verdict for bob@x: connection reset".into()),
            appended_uid: None,
            created: 0,
            updated: 0,
            submission_started_at: Some(1),
            envelope: Some(crate::outbox::Envelope {
                from: "me@x".into(),
                recipients: vec![("bob@x".into(), crate::send::RecipientRole::To)],
                unsent,
                // Written under the row's own marker.
                unsent_at: Some(1),
                ..Default::default()
            }),
        };
        assert!(listed_row(&row(Vec::new()), false).may_be_delivered);
        assert!(!listed_row(&row(vec!["bob@x".into()]), false).may_be_delivered);
    }

    /// PERSO-330: a queued row whose last pass never reached the server is
    /// listed with when the drains next try it and until when they do, and
    /// a parked row whose retries stopped says so; every other row carries
    /// none of the three.
    #[test]
    fn a_listed_row_says_when_the_outbox_retries_it_and_when_it_stopped() {
        let row = |state: OutboxState, unsent: Vec<String>, stopped: Option<i64>| {
            crate::outbox::OutboxRow {
                id: 9,
                account: "work".into(),
                target_mailbox: None,
                message_id: "<m@x>".into(),
                raw_blob: crate::store::blobs::BlobHash::parse(&"a".repeat(64)).unwrap(),
                state,
                attempts: 2,
                last_error: Some("not sent to bob@x: could not connect; nothing was sent".into()),
                appended_uid: None,
                created: 1_000,
                updated: 2_000,
                submission_started_at: None,
                envelope: Some(crate::outbox::Envelope {
                    from: "me@x".into(),
                    recipients: vec![("bob@x".into(), crate::send::RecipientRole::To)],
                    unsent,
                    retry_stopped: stopped,
                    ..Default::default()
                }),
            }
        };
        let retrying = listed_row(
            &row(OutboxState::PendingSend, vec!["bob@x".into()], None),
            false,
        );
        assert_eq!(retrying.retry_at, Some(2_000 + outbox::backoff_secs(2)));
        assert_eq!(
            retrying.retry_until,
            Some(1_000 + outbox::UNREACHED_RETRY_SECS)
        );
        assert!(!retrying.retry_stopped);

        let stopped = listed_row(
            &row(OutboxState::Failed, vec!["bob@x".into()], Some(3_000)),
            false,
        );
        assert_eq!((stopped.retry_at, stopped.retry_until), (None, None));
        assert!(stopped.retry_stopped);

        let queued = listed_row(&row(OutboxState::PendingSend, Vec::new(), None), false);
        assert_eq!(
            (queued.retry_at, queued.retry_until, queued.retry_stopped),
            (None, None, false)
        );
    }

    /// The array is the family, in method-name order, and every one of it is
    /// durable: a send outlives the client that asked for it, and a hold is
    /// ended by a decision rather than by a disconnect.
    #[test]
    fn the_family_declares_eight_durable_methods_in_name_order() {
        let names: Vec<&str> = SEND_METHOD_SPECS.iter().map(|spec| spec.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for spec in SEND_METHOD_SPECS {
            assert_eq!(spec.cancel_scope, CancelScope::Durable, "{}", spec.name);
            assert_eq!(spec.since, 1, "{}", spec.name);
        }
    }

    /// A retry admitted while another is running holds a ticket, so the second
    /// call is queued behind the first instead of being refused on a state it
    /// is watching change.
    /// One account's outbox in a tempdir, and a row in it for `draft_key`.
    fn outbox_with_row(
        draft_key: &str,
    ) -> (
        tempfile::TempDir,
        crate::store::Store,
        crate::store::BlobStore,
        i64,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        let id = outbox::enqueue(
            &store,
            &blobs,
            "acct",
            None,
            "<discarded@example.com>",
            b"Message-ID: <discarded@example.com>\r\n\r\nbody\r\n",
            &outbox::Envelope {
                from: "me@example.com".to_string(),
                recipients: vec![(
                    "bob@example.com".to_string(),
                    crate::send::RecipientRole::To,
                )],
                draft_key: Some(draft_key.to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        (dir, store, blobs, id)
    }

    /// A Graph discard answers at once with the mailbox unreachable, and
    /// leaves a cleanup the next resume that reaches it carries out: the
    /// recorded draft goes, and so does the cleanup (#0063 review of
    /// b1952fc4).
    #[tokio::test]
    async fn a_graph_discard_answers_offline_and_the_resume_removes_its_draft() {
        use crate::send::graph_submit::fake::{FakeGraph, Fault, Step};
        let (_dir, store, blobs, id) = outbox_with_row("id:discard-graph");
        let graph = FakeGraph::default();
        let draft = graph.plant_draft("<exchange-own@fake>");
        outbox::set_graph_draft(&store, id, Some(&draft)).unwrap();
        graph
            .0
            .lock()
            .unwrap()
            .faults
            .push((Step::Lookup, Fault::Refuse));

        let Discarded {
            answer,
            kept_version,
        } = discard_in(&store, &blobs, "acct", true, id).unwrap();
        assert!(!kept_version, "a plain mail keeps no invitation version");
        assert_eq!(answer["discarded"], true);
        assert_eq!(answer["message_id"], "<discarded@example.com>");
        assert!(
            outbox::load(&store, id).unwrap().is_none(),
            "the row is gone"
        );
        assert_eq!(
            outbox::server_cleanups(&store, "acct").unwrap(),
            vec![outbox::ServerCleanup {
                id: 1,
                message_id: "<discarded@example.com>".to_string(),
                graph_draft: Some(draft.clone()),
            }]
        );

        crate::send::graph_submit::clear_server_cleanups(&store, "acct", &graph).await;
        assert_eq!(
            graph.drafts(),
            std::slice::from_ref(&draft),
            "offline: kept"
        );
        assert_eq!(outbox::server_cleanups(&store, "acct").unwrap().len(), 1);

        graph.0.lock().unwrap().faults.clear();
        crate::send::graph_submit::clear_server_cleanups(&store, "acct", &graph).await;
        assert!(graph.drafts().is_empty(), "no orphan draft");
        assert!(outbox::server_cleanups(&store, "acct").unwrap().is_empty());
    }

    /// Only a Graph row that is not `done` leaves a cleanup: an SMTP row has
    /// no server draft, and a `done` row's draft was sent.
    #[test]
    fn a_done_or_smtp_discard_leaves_no_cleanup() {
        let (_dir, store, blobs, id) = outbox_with_row("id:discard-smtp");
        discard_in(&store, &blobs, "acct", false, id).unwrap();
        assert!(outbox::load(&store, id).unwrap().is_none());
        assert!(outbox::server_cleanups(&store, "acct").unwrap().is_empty());

        let (_dir, store, blobs, id) = outbox_with_row("id:discard-done");
        outbox::record_submission(&store, &blobs, id, &outbox::SubmitOutcome::Accepted).unwrap();
        assert_eq!(
            outbox::load(&store, id).unwrap().unwrap().state,
            OutboxState::Done
        );
        discard_in(&store, &blobs, "acct", true, id).unwrap();
        assert!(outbox::server_cleanups(&store, "acct").unwrap().is_empty());
    }

    /// A row a send in this process is working on is not discarded: that send
    /// may be about to create the draft the cleanup is meant to find.
    #[test]
    fn a_row_being_sent_is_not_discarded() {
        let (_dir, store, blobs, id) = outbox_with_row("id:discard-busy");
        let held = crate::send::SendAdmission::claim("acct", "id:discard-busy").unwrap();
        let refused = discard_in(&store, &blobs, "acct", true, id).unwrap_err();
        assert!(
            refused.message.contains("being sent right now"),
            "{}",
            refused.message
        );
        assert!(outbox::load(&store, id).unwrap().is_some());
        drop(held);
        discard_in(&store, &blobs, "acct", true, id).unwrap();
    }

    /// A send that ended asks its account's runtime for a drain, so the
    /// delete of the draft's server copy it queued (and the `\Answered` flag)
    /// goes out in seconds rather than at the next sync tick (#0143, the TUM
    /// draft that stayed in Outlook's Drafts for eight minutes after its
    /// send). An account with no runtime is no error.
    #[tokio::test]
    async fn a_finished_send_asks_its_runtime_for_a_drain() {
        use crate::daemon::runtime::account::{AccountRuntime, DrainHook, TickHooks};
        use futures::future::FutureExt;

        let dir = tempfile::tempdir().unwrap();
        let quiet: DrainHook = Arc::new(|_ctx| async { String::new() }.boxed());
        let runtime = AccountRuntime::start_at_with_hooks(
            dir.path(),
            AccountConfig {
                name: "tum".to_string(),
                ..Default::default()
            },
            1,
            TickHooks {
                outbox: Arc::clone(&quiet),
                mutations: quiet,
                body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
            },
        )
        .unwrap();
        let runtime = Arc::new(runtime);
        let table = crate::daemon::server::RuntimeTable::default();
        table.insert(Arc::clone(&runtime));
        let mut requests = runtime.drain_requests();
        assert!(!requests.has_changed().unwrap(), "nothing asked yet");

        drain_after_send(&table, "tum");
        assert!(
            requests.has_changed().unwrap(),
            "the send asked for a drain"
        );
        requests.borrow_and_update();

        drain_after_send(&table, "proton");
        assert!(!requests.has_changed().unwrap(), "another account's send");
    }

    #[test]
    fn a_ticket_is_what_says_a_retry_is_running() {
        assert!(!retry_running("ticket-test"));
        {
            let _ticket = RetryTicket::take("ticket-test");
            assert!(retry_running("ticket-test"));
        }
        assert!(!retry_running("ticket-test"));
    }
}
