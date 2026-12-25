//! The `draft.*` family: the nine methods behind the draft slice (P4-U6).
//!
//! `mp draft new`, `mp draft list`, `mp draft validate`, `mp draft approve`, `mp draft unapprove`,
//! `mp draft path`, `mp draft edit`, `mp draft reply [--all]`, `mp draft forward` and the bare-selector
//! dry run all answer from here, byte-identically to the pre-daemon binary,
//! which `tests/daemon_draft_slice.rs` is the gate on.
//!
//! # One resolver, and mutators that take an id
//!
//! `draft.path` is the family's resolver: it takes what the user typed
//! (`<id>`, `drafts/<id>`, `mp://<account>/drafts/<id>`) and answers the
//! canonical selector, the canonical path and the current status. Which
//! *account* a selector names stays a client-side decision, exactly as in the
//! read slice, because `Selector::parse` needs no store.
//!
//! It answers from a **fresh directory scan**
//! ([`crate::store::drafts::index_dir`]), not from the watcher's settled
//! inventory. The pre-daemon binary rebuilt the drafts index at the start of
//! every command, so `mp draft new … && mp draft approve …`, and an agent writing a
//! file that the next `mp draft list` shows, both work with no delay; a resolution
//! that waited for a poll plus a debounce would answer "no such draft" for up
//! to a second. The scan costs one `stat` plus one parse per file of one
//! directory, and takes neither an engine lock nor a store.
//!
//! A file that will not parse has no `id:` and is named by its stem: a scan
//! reports it as skipped rather than as a row, and the watcher announces it
//! under that stem. The watcher stays the *fallback* of the two status
//! mutators, and that stem is the id `draft.approve` refuses with `-32010`
//! `draft_invalid` (P3b-U10); `draft.discard` falls back to the same scan's
//! skips instead, the listing a client took the stem from, and retires the
//! file.
//!
//! # Paths
//!
//! Every result is path-free except the fields whose whole point is a path, and
//! each of those is absolute and under `<data>/accounts/<account>/drafts/`. The
//! store, the blobs and the runtime directory stay invisible.
//!
//! # Refusals
//!
//! The sentence a user sees may not depend on which process did the looking, so
//! a refusal here is worded the way the command has always worded it:
//! [`crate::selector::draft_not_found`] for an id nothing resolves to, and the
//! `mark_as_approved` / `mark_as_draft` sentences for a draft that has already
//! been sent, carrying `{account, id, status}` so a client can tell the case
//! apart without reading English. An id whose draft went out and was retired
//! into `drafts/.retired/` is answered "already sent" with the same
//! `status: sent` (PERSO-317), rather than "no match". One the draft mirror
//! retired because its copy left the server's Drafts folder, with no sent
//! record of the id, is answered "sent or discarded from another machine or
//! mail client" with `copy_gone: true`, and names the search of the account's
//! sent mail that tells the two apart.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{json, Value};

use mp_protocol::draft::{
    DraftAttachment, DraftAttachments, DraftCollision, DraftCreated, DraftEntry, DraftHtml,
    DraftKind, DraftListing, DraftLocation, DraftMessage, DraftPreview, DraftReport, DraftSkip,
    DraftSource, DraftValidation,
};
use mp_protocol::events::{DraftInvalid, KIND_DRAFT_INVALID};
use mp_protocol::{ErrorCode, RpcError};

use crate::config::{AccountConfig, EmailSettings};
use crate::draft::{DraftRecipientEdit, SourceMessage};
use crate::selector::{Namespace, Selector};
use crate::store::drafts::{DraftRow, SkippedDraft};
use crate::store::read::MessageRow;
use crate::store::{BlobStore, Store};
use crate::types::{EmailDraft, EmailFrontmatter, EmailStatus};

use crate::daemon::config::ConfigStore;
use crate::daemon::watch::{diagnostics_of, DraftWatch};

use super::super::dispatch::{
    CancelToken, ClientCtx, Dispatcher, DomainError, Method, MethodKind, MethodSpec, Outcome,
    ResourceId,
};
use super::{internal, invalid_params, string_param};

/// The ten methods of the family, in method-name order.
///
/// Four queries read the directory and six commands write or remove one. All
/// ten are durable: a draft written half way because its caller hung up is
/// exactly what this family must never produce, and none of them runs long
/// enough to be worth cancelling.
pub const DRAFT_METHOD_SPECS: [MethodSpec; 10] = [
    MethodSpec::new("draft.approve", MethodKind::Command, 1),
    MethodSpec::new("draft.create", MethodKind::Command, 1),
    MethodSpec::new("draft.demote", MethodKind::Command, 1),
    MethodSpec::new("draft.discard", MethodKind::Command, 1),
    MethodSpec::new("draft.forward", MethodKind::Command, 1),
    MethodSpec::new("draft.list", MethodKind::Query, 1),
    MethodSpec::new("draft.path", MethodKind::Query, 1),
    MethodSpec::new("draft.preview", MethodKind::Query, 1),
    MethodSpec::new("draft.reply", MethodKind::Command, 1),
    MethodSpec::new("draft.validate", MethodKind::Query, 1),
];

/// The draft built from a message the client holds rather than from a row the
/// store holds (`DFT-08`, `DFT-09`, P5-U10d, #0126).
///
/// A command and durable like the five above, served by the same type, and in
/// a separate array for the reason `MESSAGE_MARKDOWN_METHOD_SPECS` is one:
/// `tests/daemon_draft_slice.rs`, `tests/daemon_mutation_slice.rs` and
/// `tests/daemon_draft_watch.rs` each pin [`DRAFT_METHOD_SPECS`] at exactly
/// the ten names P4-U7 left it at, two of them at compile time, so growing it
/// would edit three pinned tests to say something they were not written to
/// say.
pub const DRAFT_FROM_MESSAGE_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    "draft.create_from_message",
    MethodKind::Command,
    1,
)];

/// A draft's attachment list (#0131): read it, append a file, remove an entry.
///
/// What the TUI's `ta` and the desktop's attach dialog and preview did by
/// rewriting the file behind the daemon's back. In an array of its own for
/// the reason [`DRAFT_FROM_MESSAGE_METHOD_SPECS`] is one; `draft.attachments`
/// is a query and the other two are durable commands, like the family.
pub const DRAFT_ATTACHMENT_METHOD_SPECS: [MethodSpec; 3] = [
    MethodSpec::new("draft.attach", MethodKind::Command, 1),
    MethodSpec::new("draft.attachments", MethodKind::Query, 1),
    MethodSpec::new("draft.detach", MethodKind::Command, 1),
];

/// The HTML part a draft would be sent with, as a browser rendition
/// (PERSO-136): what the TUI's `tb` previews on a Drafts row.
///
/// A query, since it reads the draft and writes nothing, and in an array of
/// its own for the reason [`DRAFT_FROM_MESSAGE_METHOD_SPECS`] is one.
pub const DRAFT_HTML_METHOD_SPECS: [MethodSpec; 1] =
    [MethodSpec::new("draft.html", MethodKind::Query, 1)];

/// The header edit of an existing draft: what the TUI's `ce` and the
/// desktop's recipients dialog did by rewriting the file in the client.
///
/// A durable command, in an array of its own for the reason
/// [`DRAFT_FROM_MESSAGE_METHOD_SPECS`] is one.
pub const DRAFT_HEADERS_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    mp_protocol::draft::METHOD_DRAFT_SET_HEADERS,
    MethodKind::Command,
    1,
)];

/// The hand resolve of a drafts-mirror conflict (PERSO-395): the conflict
/// copy's text or its draft's is kept, the other retired.
///
/// A durable command, in an array of its own for the reason
/// [`DRAFT_FROM_MESSAGE_METHOD_SPECS`] is one.
pub const DRAFT_RESOLVE_METHOD_SPECS: [MethodSpec; 1] = [MethodSpec::new(
    mp_protocol::draft::METHOD_DRAFT_RESOLVE,
    MethodKind::Command,
    1,
)];

/// One of the seventeen, selected by its own [`MethodSpec`].
///
/// One type for the family because they share every dependency and differ only
/// in which body below they run; the dispatcher registers seventeen instances, so
/// each still declares itself separately.
pub struct DraftMethod {
    /// Which of [`DRAFT_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload decides which accounts exist.
    pub config: Arc<ConfigStore>,
    /// The settled inventory an unparseable draft resolves through.
    pub watch: Arc<DraftWatch>,
    /// The state whose revision a command reports.
    pub canonical: Arc<crate::daemon::state::CanonicalState>,
    /// The server copies downloaded lately, which a forward of a hit shares
    /// with the reads before it.
    pub copies: Arc<crate::daemon::server_copies::ServerCopies>,
    /// The account runtimes, which a discard of a mirrored draft asks for a
    /// drain so the delete of its server copy goes out soon (#0143).
    pub runtimes: Arc<crate::daemon::server::RuntimeTable>,
}

/// Register the family from the one array that declares it.
pub fn register(
    dispatcher: &mut Dispatcher,
    config: Arc<ConfigStore>,
    watch: Arc<DraftWatch>,
    canonical: Arc<crate::daemon::state::CanonicalState>,
    copies: Arc<crate::daemon::server_copies::ServerCopies>,
    runtimes: Arc<crate::daemon::server::RuntimeTable>,
) {
    for spec in DRAFT_METHOD_SPECS
        .into_iter()
        .chain(DRAFT_FROM_MESSAGE_METHOD_SPECS)
        .chain(DRAFT_ATTACHMENT_METHOD_SPECS)
        .chain(DRAFT_HTML_METHOD_SPECS)
        .chain(DRAFT_HEADERS_METHOD_SPECS)
        .chain(DRAFT_RESOLVE_METHOD_SPECS)
    {
        dispatcher.register(Arc::new(DraftMethod {
            spec,
            config: Arc::clone(&config),
            watch: Arc::clone(&watch),
            canonical: Arc::clone(&canonical),
            copies: Arc::clone(&copies),
            runtimes: Arc::clone(&runtimes),
        }));
    }
}

impl Method for DraftMethod {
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
            let accounts = snapshot.accounts.as_slice();
            let email = &snapshot.config.email;
            let server = super::message_eml::ServerLeg {
                secrets: snapshot.config.secrets_backend,
                copies: &self.copies,
            };
            let result = match self.spec.name {
                "draft.approve" => self.set_status(&params, accounts, true),
                "draft.attach" => attach(&params, accounts),
                "draft.attachments" => attachments(&params, accounts),
                "draft.detach" => detach(&params, accounts),
                "draft.create" => create(&params, accounts, email),
                "draft.create_from_message" => create_from_message(&params, accounts, email),
                "draft.demote" => self.set_status(&params, accounts, false),
                "draft.discard" => discard(&params, accounts, &self.runtimes),
                "draft.forward" => match flag(&params, "as_attachment") {
                    Ok(true) => forward_as_attachment(&params, accounts, email, server).await,
                    Ok(false) if hit_source(&params) => {
                        forward_hit_inline(&params, accounts, email, server).await
                    }
                    Ok(false) => from_source(&params, accounts, email, false, None),
                    Err(e) => Err(e),
                },
                "draft.html" => html(
                    &params,
                    accounts,
                    email,
                    snapshot.config.reader.remote_images,
                ),
                "draft.list" => list(&params, accounts, &self.watch),
                "draft.path" => path(&params, accounts),
                "draft.preview" => preview(&params, accounts, email),
                "draft.reply" => from_source(&params, accounts, email, true, None),
                "draft.resolve" => resolve_conflict(&params, accounts, &self.runtimes),
                "draft.set_headers" => set_headers(&params, accounts, email),
                _ => validate(&params, accounts),
            };
            let result = result.map_err(DomainError::from)?;
            if CREATING_METHODS.contains(&self.spec.name) {
                snapshot_created(&snapshot.config.voice_snapshots, &result);
            }
            if self.spec.kind == MethodKind::Query {
                return Ok(Outcome::query(result));
            }
            // Every command of this family answers about one draft and carries
            // its id, which is the resource a client's cached row is keyed by.
            // The one exception is the `draft.discard` sweep, which answers
            // about a whole account and names no draft: it invalidates the
            // account's drafts rather than one row.
            let account = result["account"].as_str().unwrap_or_default();
            let resource = match result["id"].as_str() {
                Some(id) => format!("draft:{account}/{id}"),
                None => format!("draft:{account}"),
            };
            let mut resources = vec![ResourceId::new(resource)];
            // A resolve changes two drafts: the one that stays and the one
            // retired, whose cached row goes too.
            if let Some(dropped) = result["dropped"].as_str() {
                resources.push(ResourceId::new(format!("draft:{account}/{dropped}")));
            }
            Ok(Outcome::command(
                result,
                self.canonical.revision().get(),
                resources,
            ))
        })
    }
}

/// The methods of this family that write a new draft, every one of them
/// answering with [`created`]'s `DraftCreated`.
const CREATING_METHODS: [&str; 4] = [
    "draft.create",
    "draft.create_from_message",
    "draft.forward",
    "draft.reply",
];

/// Snapshot the draft a creating method just answered with, for the voice
/// lane ([`crate::voice_snapshot`]): after the file is complete and before
/// the client that asked for it can open it in an editor. Best effort: the
/// draft is created whatever happens here.
fn snapshot_created(config: &crate::config::VoiceSnapshotsConfig, created: &Value) {
    if let (Some(account), Some(path)) = (created["account"].as_str(), created["path"].as_str()) {
        crate::voice_snapshot::record_created(config, account, Path::new(path));
    }
}

impl DraftMethod {
    /// `draft.approve` and `draft.demote`: the same surgical rewrite of one
    /// line, in the two directions.
    fn set_status(
        &self,
        params: &Value,
        accounts: &[AccountConfig],
        approve: bool,
    ) -> Result<Value, RpcError> {
        let account = configured(accounts, &string_param(params, "account")?)?;
        let name = account.name.clone();
        let id = string_param(params, "id")?;

        // The scan first, so a draft written a millisecond ago is addressable
        // and a file that will not parse is refused under its stem; the
        // watcher second, for a file it announced that the scan has not
        // listed, which is the id the refusal below is about.
        let path = match resolve(&name, &id) {
            Ok(row) => row.path,
            Err(refused) if refused.code == ErrorCode::DraftInvalid.code() => return Err(refused),
            Err(miss) => self.watch.resolve(&name, &id).ok_or(miss)?,
        };

        let draft = crate::draft::parse_email_draft(&path)
            .map_err(|_| refuse_unparseable(&name, &id, &path))?;
        let status = draft.frontmatter.status.to_string();
        if status == "sent" {
            return Err(RpcError {
                code: super::INVALID_PARAMS,
                message: if approve {
                    "Cannot approve an already sent email".to_string()
                } else {
                    "Cannot revert a sent email back to draft".to_string()
                },
                data: Some(json!({"account": name, "id": id, "status": status})),
            });
        }
        if approve {
            crate::draft::mark_as_approved(&path)
        } else {
            crate::draft::mark_as_draft(&path)
        }
        .map_err(|e| internal(format!("rewriting {}: {e:#}", path.display())))?;

        Ok(json!({
            "account": name,
            "id": id,
            "status": if approve { "approved" } else { "draft" },
            "path": path.display().to_string(),
        }))
    }
}

// ---------------------------------------------------------------------------
// The queries
// ---------------------------------------------------------------------------

/// The `result` of `draft.list`: the index projection of one directory, plus
/// what the scan could not make sense of.
///
/// A broken file is a warning about the directory rather than a failure of the
/// command, so it travels beside the rows instead of replacing them (#0080).
///
/// Each row carries the `server` member the watcher would publish for the
/// file as it is now (#0143), once the account's runtime has handed the
/// watcher its mirror state.
fn list(params: &Value, accounts: &[AccountConfig], watch: &DraftWatch) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let status = match params.get("status") {
        None | Some(Value::Null) => None,
        Some(Value::String(status)) if matches!(status.as_str(), "draft" | "approved" | "sent") => {
            Some(status.clone())
        }
        Some(other) => {
            return Err(invalid_params(format!(
                "status {other} is none of \"draft\", \"approved\", \"sent\""
            )))
        }
    };

    let (rows, collisions, skipped) =
        crate::store::drafts::index_dir_parsed(&crate::config::drafts_dir(&account.name));
    let marks = super::super::notes::NoteMarks::load(&super::super::notes::path());
    let listing = DraftListing {
        account: account.name.clone(),
        drafts: rows
            .iter()
            .filter(|(row, _)| status.as_deref().is_none_or(|status| row.status == status))
            .map(|(row, draft)| {
                let entry = entry(&account.name, row, draft);
                DraftEntry {
                    server: watch.server_of(&account.name, &row.id, &row.path),
                    note: marks.of_draft(&account.name, &row.id),
                    ..entry
                }
            })
            .collect(),
        skipped: wire_skips(&skipped),
        collisions: collisions
            .iter()
            .map(|collision| DraftCollision {
                id: collision.id.clone(),
                kept: collision.kept.display().to_string(),
                shadowed: collision.shadowed.display().to_string(),
            })
            .collect(),
    };
    to_value("draft.list", &listing)
}

/// One listed row.
///
/// `valid` is about the file and `ready` is about whether it would send, which
/// is the same split the watcher publishes: a draft with no subject parses
/// perfectly and would not go out.
///
/// `subject` is the frontmatter's own field rather than the index's, which
/// drops an empty one: an empty subject stays an empty subject here, and the
/// client decides that a blank one prints no line.
///
/// `draft` is the parse the index scan already made (PERSO-223), so a listed
/// row is valid by construction: a file that would not parse is in `skipped`.
fn entry(account: &str, row: &DraftRow, draft: &EmailDraft) -> DraftEntry {
    DraftEntry {
        id: row.id.clone(),
        selector: Selector::for_draft(account, &row.id).to_string(),
        path: row.path.display().to_string(),
        status: row.status.clone(),
        to: row.to.clone(),
        cc: row.cc.clone(),
        bcc: draft.frontmatter.bcc.clone(),
        subject: Some(draft.frontmatter.subject.clone()),
        date: row.date.clone(),
        valid: true,
        ready: crate::draft::validate_draft(draft).is_ok(),
        server: None,
        note: None,
    }
}

/// The `result` of `draft.validate`: one report per draft, in listing order,
/// and the files that would not parse, or one report for the draft a
/// selector names.
///
/// The daemon refuses nothing about the drafts themselves: an invalid draft is
/// an answer, and the exit code stays the client's decision. A file that does
/// not parse is one too, named by path as `draft.list` names it (PERSO-298):
/// leaving it out would report a directory of broken drafts as one with
/// nothing to validate.
fn validate(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let mut skipped = Vec::new();
    let reports: Vec<DraftReport> = match addressed(params, &account.name)? {
        Some(key) => match resolve(&account.name, &key) {
            Ok(row) => vec![report(
                &account.name,
                &row,
                crate::draft::parse_email_draft(&row.path),
            )],
            // The stem of a file that does not parse is reported invalid with
            // the line that stops it, the refusal's own words, since here an
            // invalid draft is an answer (PERSO-359).
            Err(refused) if refused.code == ErrorCode::DraftInvalid.code() => {
                vec![DraftReport {
                    id: key.clone(),
                    selector: Selector::for_draft(&account.name, &key).to_string(),
                    valid: false,
                    error: Some(refused.message),
                    warnings: Vec::new(),
                }]
            }
            Err(miss) => return Err(miss),
        },
        None => {
            let (rows, _, skips) =
                crate::store::drafts::index_dir_parsed(&crate::config::drafts_dir(&account.name));
            skipped = wire_skips(&skips);
            rows.into_iter()
                .map(|(row, draft)| report(&account.name, &row, Ok(draft)))
                .collect()
        }
    };
    to_value(
        "draft.validate",
        &DraftValidation {
            account: account.name.clone(),
            reports,
            skipped,
        },
    )
}

/// The files a scan skipped, as the wire names them: by path, with the
/// scan's one-line parse error.
fn wire_skips(skipped: &[SkippedDraft]) -> Vec<DraftSkip> {
    skipped
        .iter()
        .map(|skip| DraftSkip {
            path: skip.path.display().to_string(),
            error: skip.error.clone(),
        })
        .collect()
}

/// One draft's diagnostics, in the two fields `mp draft validate` prints: the single
/// line after the dash, and the warnings it joins with `", "`.
///
/// `parsed` is the index scan's parse when there was one (PERSO-223), so a
/// listed draft is read once.
fn report(account: &str, row: &DraftRow, parsed: anyhow::Result<EmailDraft>) -> DraftReport {
    let outcome = parsed.and_then(|draft| crate::draft::validate_draft(&draft));
    DraftReport {
        id: row.id.clone(),
        selector: Selector::for_draft(account, &row.id).to_string(),
        valid: outcome.is_ok(),
        error: outcome.as_ref().err().map(|e| e.to_string()),
        warnings: outcome.unwrap_or_default(),
    }
}

/// The `result` of `draft.path`: the family's resolver.
fn path(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let row = resolve(&account.name, &addressed_one(params, &account.name)?)?;
    to_value(
        "draft.path",
        &DraftLocation {
            account: account.name.clone(),
            id: row.id.clone(),
            selector: Selector::for_draft(&account.name, &row.id).to_string(),
            path: row.path.display().to_string(),
            status: row.status.clone(),
        },
    )
}

/// The `result` of `draft.preview`: the record the dry run renders, field for
/// field, including the two cut-offs of [`crate::draft::preview_draft`] that a
/// client re-implementing them would get wrong.
///
/// `full: true` lifts both cut-offs: the body arrives whole and
/// `body_truncated` is `false`. The desktop's draft preview asks for it,
/// since a reader pane has room for the whole draft (PERSO-101); the CLI's
/// dry run and send echo leave it out and keep the renderer's cut.
fn preview(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let full = match params.get("full") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(full)) => *full,
        Some(_) => return Err(invalid_params("full is a boolean")),
    };
    let row = resolve(&account.name, &addressed_one(params, &account.name)?)?;
    let draft = crate::draft::parse_email_draft(&row.path)
        .map_err(|_| refuse_unparseable(&account.name, &row.id, &row.path))?;
    let outcome = crate::draft::validate_draft(&draft);
    let (body, body_truncated) = if full {
        (draft.body_markdown.clone(), false)
    } else {
        // 500 characters for the text and 500 bytes for the `...` line:
        // two rules, both the renderer's, decided here so that no client
        // has to re-derive either.
        (
            draft.body_markdown.chars().take(500).collect(),
            draft.body_markdown.len() > 500,
        )
    };

    to_value(
        "draft.preview",
        &DraftPreview {
            account: account.name.clone(),
            id: row.id.clone(),
            selector: Selector::for_draft(&account.name, &row.id).to_string(),
            path: row.path.display().to_string(),
            from: draft
                .frontmatter
                .from
                .clone()
                .unwrap_or_else(|| account.default_from.clone()),
            to: draft.frontmatter.to.clone(),
            cc: draft.frontmatter.cc.clone(),
            bcc: draft.frontmatter.bcc.clone(),
            subject: draft.frontmatter.subject.clone(),
            body,
            body_truncated,
            status: draft.frontmatter.status.to_string(),
            valid: outcome.is_ok(),
            error: outcome.as_ref().err().map(|e| e.to_string()),
            warnings: outcome.unwrap_or_default(),
            font_family: email.font_family.clone(),
            font_size: email.font_size.clone(),
            // Always absent for the CLI dry run: the body already carries the
            // signature (#0099).
            signature: None,
        },
    )
}

/// The `result` of `draft.html` `{account, id|selector}`: the `text/html`
/// part `send.draft` would send for this draft, hardened for a browser
/// (PERSO-136).
///
/// The body is [`crate::send::draft_html_body`], the function the SMTP bytes
/// and the Graph body are both built by, over the same `[email]` settings the
/// send reads and with the same send-time signature, which is none: the
/// draft's body already carries its signature (#0099), which is why
/// `send.draft`'s context passes `None` too. The quoted original of a reply
/// or a forward is the companion `.html` beside the draft, as on the send.
///
/// The hardening is `message.html`'s: a UTF-8 charset and the CSP meta tag,
/// since the quote is a sender's markup and a browser opens the file with no
/// headers; `remote_images`, `[reader] remote_images` of the live
/// configuration, chooses its policy as it does a message's (PERSO-352).
/// The status is not checked, so an unapproved draft previews too;
/// a file that will not parse is the family's `-32010`, and one over the
/// 8 MiB inline limit is `-32004 frame_too_large` with `{limit, seen}`.
fn html(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
    remote_images: bool,
) -> Result<Value, RpcError> {
    use mp_protocol::rendition::MAX_INLINE_HTML_BYTES;

    let account = configured(accounts, &string_param(params, "account")?)?;
    let row = resolve(&account.name, &addressed_one(params, &account.name)?)?;
    let draft = crate::draft::parse_email_draft(&row.path)
        .map_err(|_| refuse_unparseable(&account.name, &row.id, &row.path))?;
    let body = crate::send::draft_html_body(&draft, email, None);
    let rendition =
        crate::parse::inject_csp_meta(&crate::parse::ensure_utf8_charset(&body), remote_images);

    let bytes = rendition.len();
    if bytes > MAX_INLINE_HTML_BYTES {
        return Err(RpcError {
            code: ErrorCode::FrameTooLarge.code(),
            message: format!(
                "the HTML rendition of draft {} is {bytes} bytes, over the \
                 {MAX_INLINE_HTML_BYTES}-byte inline limit",
                row.id
            ),
            data: Some(json!({"limit": MAX_INLINE_HTML_BYTES, "seen": bytes})),
        });
    }
    to_value(
        "draft.html",
        &DraftHtml {
            account: account.name.clone(),
            id: row.id.clone(),
            selector: Selector::for_draft(&account.name, &row.id).to_string(),
            html: rendition,
            bytes: bytes as u64,
            remote_images,
        },
    )
}

// ---------------------------------------------------------------------------
// The writers
// ---------------------------------------------------------------------------

/// The `result` of `draft.create`: a skeleton in the account's drafts
/// directory, with the id already in the file.
///
/// The `.md` suffixing rule is the daemon's, because the daemon owns the
/// directory the file lands in: `mp draft new note` writes `note.md` and
/// `mp draft new note.txt` writes `note.txt`.
///
/// `body` and `headers` are the compose wizard's (#0131): the text typed
/// inline, above the signature, and the recipients and subject, with
/// `draft.forward`'s contract. Both are optional, so `mp draft new` writes the
/// skeleton as before; with them the file is complete in one call rather than
/// rewritten by the client behind the daemon's back.
///
/// A `signature` the caller names is recorded in the draft's `signature:`
/// frontmatter as well as spliced into its body, which is what the TUI's
/// wizard wrote when it wrote the file itself: a later header edit preselects
/// the signature the draft carries rather than the account default.
pub(super) fn create(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let name = string_param(params, "name")?;
    let body = body_param(params)?.unwrap_or_default();
    let headers = recipient_headers(params)?;
    let file_name = match Path::new(&name).extension() {
        Some(_) => name.clone(),
        None => format!("{name}.md"),
    };

    let dir = crate::config::drafts_dir(&account.name);
    crate::config::create_private_dir_all(&dir)
        .map_err(|e| internal(format!("creating {}: {e}", dir.display())))?;
    let path = dir.join(&file_name);
    if path.exists() {
        return Err(RpcError {
            code: super::INVALID_PARAMS,
            message: format!("A draft already exists at {}", path.display()),
            data: Some(json!({
                "account": account.name,
                "name": name,
                "path": path.display().to_string(),
            })),
        });
    }

    // The id is minted here rather than by a later index pass, so the selector
    // handed out is the one in the file from its first byte.
    let id = crate::store::drafts::new_id();
    let skeleton = crate::draft::new_draft_with_body(
        &account.default_from,
        &chrono::Utc::now().to_rfc2822(),
        &id,
        &body,
        signature_of(account, params, email).as_deref(),
    );
    std::fs::write(&path, skeleton)
        .map_err(|e| internal(format!("writing {}: {e}", path.display())))?;
    if let Some(headers) = headers {
        crate::draft::rewrite_draft_recipients(&path, &headers)
            .map_err(|e| internal(format!("writing the headers of {}: {e:#}", path.display())))?;
    }
    if let Some(name) = named_signature(params) {
        crate::draft::set_draft_signature_name(&path, name).map_err(|e| {
            internal(format!(
                "writing the signature of {}: {e:#}",
                path.display()
            ))
        })?;
    }

    created(account, &id, &path, None)
}

/// The `result` of `draft.create_from_message`: a reply, a reply-all or a
/// forward built from a message the caller holds (`DFT-08`, `DFT-09`, #0126).
///
/// The one draft `draft.reply` and `draft.forward` cannot build. Every form of
/// their `source` is an address into the store, and this is the server-search
/// hit that resolved to no local row: no `messages.id`, no uid, no selector,
/// and a body the client is already rendering. So the message travels instead
/// of an address.
///
/// It reads no message store, which is what lets it quote for an account that
/// has none, and it **ingests nothing**: no row appears in a mailbox and no
/// unread count moves. The overlay has a separate key for downloading the
/// message, and that key is `message.fetch`.
///
/// The id is minted and written into the file here, as [`create`] does, rather
/// than through [`crate::draft::create_draft_from_source`]: that helper ends
/// with `store::drafts::refresh_account`, which opens - and therefore creates -
/// the account's store, and an account with no store may not be handed one by
/// a draft (P5-U10's rule, since materialising an empty database turns the
/// read family's `-32006` into empty answers). Nothing is owed by skipping it:
/// every query of this family answers from a fresh directory scan, which is
/// what makes a draft written a millisecond ago addressable.
///
/// It carries no attachments. A forward built from a stored row materialises
/// the original parts; a client holding a server-only hit has none, because
/// `message.search_server` streams an envelope and two body renditions.
fn create_from_message(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let kind = match params.get("kind") {
        Some(value) => serde_json::from_value::<DraftKind>(value.clone()).map_err(|_| {
            invalid_params(format!(
                "kind is one of reply, reply_all or forward, got {value}"
            ))
        })?,
        None => return Err(invalid_params("kind is one of reply, reply_all or forward")),
    };
    let message = match params.get("message") {
        Some(value @ Value::Object(_)) => serde_json::from_value::<DraftMessage>(value.clone())
            .map_err(|e| invalid_params(format!("message is not a quotable message: {e}")))?,
        Some(other) => {
            return Err(invalid_params(format!(
                "message is the object a reply quotes, got {other}"
            )))
        }
        None => return Err(invalid_params("message is the object a reply quotes")),
    };

    // The shape `mp_core::draft::source_from_fetched` builds from a fetch,
    // filled from the payload instead: same builder, same file, and no parts,
    // because the client holds none.
    let source = SourceMessage {
        from: message.from,
        to: message.to,
        cc: message.cc,
        subject: message.subject,
        message_id: message.message_id,
        date: Some(message.date_display),
        body: message.body_text.trim().to_string(),
        attachments: Vec::new(),
        html: message.html_body,
        reply_to: message.reply_to,
    };

    let dir = crate::config::drafts_dir(&account.name);
    let signature = signature_of(account, params, email);
    let path = match kind {
        DraftKind::Reply | DraftKind::ReplyAll => crate::draft::create_reply_draft_from(
            &source,
            matches!(kind, DraftKind::ReplyAll),
            &account.default_from,
            Some(&dir),
            signature.as_deref(),
        ),
        DraftKind::Forward => crate::draft::create_forward_draft_from(
            &source,
            &account.default_from,
            Some(&dir),
            signature.as_deref(),
        ),
    }
    .map_err(|e| internal(format!("writing the draft of {}: {e:#}", account.name)))?;

    // The id goes in before the selector is handed out, which is what makes
    // that selector resolve the moment it is printed (#0050).
    let id = crate::store::drafts::new_id();
    crate::draft::set_draft_id(&path, &id)
        .map_err(|e| internal(format!("minting the id of {}: {e:#}", path.display())))?;

    created(account, &id, &path, None)
}

/// The `result` of `draft.reply` and `draft.forward`: a draft built from a
/// stored message, naming the message it answers.
///
/// The source is addressed the way the read slice addresses one, and the
/// builder is [`crate::draft::create_draft_from_source`], so the file is the
/// one the CLI wrote before this: the same subject prefixing, the same recorded
/// `in_reply_to`, the same carried attachments.
///
/// `eml` is the forward-as-attachment case: the path of the source's own
/// `.eml`, which the draft carries instead of the original's parts (they are
/// inside it).
///
/// `body` is [`body_param`]'s: the text `mp draft reply --body-file` and
/// `mp draft forward --body-file` hand over, first in the reply area above the
/// signature, so the draft is complete when its snapshot is taken.
fn from_source(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
    reply: bool,
    eml: Option<PathBuf>,
) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(accounts, &name)?;
    let source = params.get("source").cloned().unwrap_or(Value::Null);

    let store = Store::open(crate::config::store_path(&name))
        .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
    let (row, selector) = address_received(&source, &store, &name)?;
    let blobs = BlobStore::new(crate::config::blobs_dir(&name));
    // A forward carries the original attachments, which is the property #0006
    // exists for; a reply quotes and carries none.
    let carry = !reply && eml.is_none();
    let mut built = crate::draft::source_from_row(&store, &blobs, &row, carry)
        .map_err(|e| internal(format!("reading {name}:{}/{}: {e:#}", row.mailbox, row.uid)))?;
    drop(store);
    let as_attachment = eml.is_some();
    if let Some(eml) = eml {
        built.attachments = vec![eml];
    }

    let kind = if reply {
        crate::draft::DraftFromSource::Reply {
            all: flag(params, "all")?,
        }
    } else {
        crate::draft::DraftFromSource::Forward { as_attachment }
    };
    let headers = recipient_headers(params)?;
    let (path, written) = crate::draft::create_draft_from_source(
        &name,
        &account.default_from,
        &built,
        kind,
        headers.as_ref(),
        signature_of(account, params, email).as_deref(),
        body_param(params)?.as_deref(),
    )
    .map_err(|e| internal(format!("writing the draft of {name}: {e:#}")))?;

    created(
        account,
        &written.key,
        &path,
        Some(DraftSource {
            id: format!("{}/{}", row.mailbox, row.uid),
            selector: selector.to_string(),
        }),
    )
}

/// Whether a `draft.forward` names a server-search hit as its source.
fn hit_source(params: &Value) -> bool {
    params
        .get("source")
        .and_then(|source| source.get("hit"))
        .is_some_and(|hit| !hit.is_null())
}

/// `draft.forward` of a server-search hit, inline (PERSO-155): the forward
/// the compose wizard writes for a stored row, recipients and subject
/// included, for a hit the client holds no row for.
///
/// A hit the store has caught up with since the search is that row's forward
/// verbatim, carried parts and all. One it has not is built from the server's
/// copy, as `message.materialise_eml` downloads it and ingesting nothing, and
/// carries that copy's parts, which `draft.create_from_message` cannot: the
/// hit a client holds streams no parts.
async fn forward_hit_inline(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
    server: super::message_eml::ServerLeg<'_>,
) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(accounts, &name)?.clone();
    let source = params.get("source").cloned().unwrap_or(Value::Null);
    let given = |key: &str| !matches!(source.get(key), None | Some(Value::Null));
    if given("row_id") || given("id") || given("selector") {
        return Err(invalid_params(
            "hit is an address of its own; send it without row_id, id or selector",
        ));
    }
    let hit = super::message_eml::Hit::from_param(&account, &source["hit"])?;
    let fetched = match super::message_eml::hit_message(&account, &hit, server).await? {
        super::message_eml::HitMessage::Held(row) => {
            let mut params = params.clone();
            params["source"] = json!({"row_id": row.id});
            return from_source(&params, accounts, email, false, None);
        }
        super::message_eml::HitMessage::Server { email: fetched, .. } => fetched,
    };
    let account_dir = crate::config::account_dir(&name);
    let built = crate::draft::source_from_fetched(&account_dir, &fetched, true)
        .map_err(|e| internal(format!("reading {}: {e:#}", hit.message_id)))?;
    let headers = recipient_headers(params)?;
    let (draft, written) = crate::draft::create_draft_from_source(
        &name,
        &account.default_from,
        &built,
        crate::draft::DraftFromSource::Forward {
            as_attachment: false,
        },
        headers.as_ref(),
        signature_of(&account, params, email).as_deref(),
        body_param(params)?.as_deref(),
    )
    .map_err(|e| internal(format!("writing the draft of {name}: {e:#}")))?;
    created(&account, &written.key, &draft, None)
}

/// `draft.forward` with `as_attachment: true` (PERSO-174): the forward draft
/// [`from_source`] writes, carrying the source as one `message/rfc822` part
/// (its `.eml`, quoted thread and attachments inside) instead of the
/// original's parts.
///
/// The bytes are `message.materialise_eml`'s, so a Graph row, which is stored
/// without a raw message, is fetched from the server first. They are written
/// where a forward's carried parts already go, the source's stable
/// attachments directory, under `<date>_<subject>.eml`, whose extension is
/// what makes the send path label the part `message/rfc822`.
///
/// `source: {hit: {message_id, mailbox}}` is a server-search hit with no row,
/// addressed as `message.fetch` addresses it: the `.eml` is
/// `message.materialise_eml`'s for that hit, and the forward's headers and
/// quoted body are built from those bytes by the same builder.
async fn forward_as_attachment(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
    server: super::message_eml::ServerLeg<'_>,
) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(accounts, &name)?.clone();
    let source = params.get("source").cloned().unwrap_or(Value::Null);
    if let Some(hit) = source.get("hit").filter(|v| !v.is_null()) {
        let hit = super::message_eml::Hit::from_param(&account, hit)?;
        return forward_hit_as_attachment(params, &account, email, &hit, server).await;
    }
    let row = {
        let store = Store::open(crate::config::store_path(&name))
            .map_err(|e| internal(format!("opening the store of {name}: {e:#}")))?;
        address_received(&source, &store, &name)?.0
    };
    let (bytes, _pinned) = super::message_eml::raw_of_row(&account, &row, server).await?;
    let dir =
        crate::parse::stable_attachments_dir(&crate::config::account_dir(&name), &row.message_id);
    crate::config::create_private_dir_all(&dir)
        .map_err(|e| internal(format!("creating {}: {e}", dir.display())))?;
    let path = dir.join(crate::parse::eml_name(
        row.subject.as_deref().unwrap_or_default(),
        row.date_display.as_deref(),
    ));
    std::fs::write(&path, &bytes)
        .map_err(|e| internal(format!("writing {}: {e}", path.display())))?;
    from_source(params, accounts, email, false, Some(path))
}

/// [`forward_as_attachment`] of a server-search hit: the bytes come from
/// [`super::message_eml::raw_of_hit`], and the [`SourceMessage`] the forward
/// quotes is parsed out of them, as `mp_core::draft::source_from_fetched`
/// builds one from any fetch.
async fn forward_hit_as_attachment(
    params: &Value,
    account: &AccountConfig,
    email: &EmailSettings,
    hit: &super::message_eml::Hit,
    server: super::message_eml::ServerLeg<'_>,
) -> Result<Value, RpcError> {
    let name = account.name.as_str();
    let source = params.get("source").cloned().unwrap_or(Value::Null);
    let given = |key: &str| !matches!(source.get(key), None | Some(Value::Null));
    if given("row_id") || given("id") || given("selector") {
        return Err(invalid_params(
            "hit is an address of its own; send it without row_id, id or selector",
        ));
    }
    let (filename, bytes, _pinned) = super::message_eml::raw_of_hit(account, hit, server).await?;
    let fetched = crate::parse::parse_rfc822_to_fetched_email(&bytes).ok_or_else(|| {
        internal(format!(
            "the server's copy of {} in {name} does not parse as a message",
            hit.message_id
        ))
    })?;
    let account_dir = crate::config::account_dir(name);
    let mut built = crate::draft::source_from_fetched(&account_dir, &fetched, false)
        .map_err(|e| internal(format!("reading {}: {e:#}", hit.message_id)))?;
    let dir = crate::parse::stable_attachments_dir(&account_dir, &hit.message_id);
    crate::config::create_private_dir_all(&dir)
        .map_err(|e| internal(format!("creating {}: {e}", dir.display())))?;
    let path = dir.join(filename);
    std::fs::write(&path, &bytes)
        .map_err(|e| internal(format!("writing {}: {e}", path.display())))?;
    built.attachments = vec![path];

    let headers = recipient_headers(params)?;
    let (draft, written) = crate::draft::create_draft_from_source(
        name,
        &account.default_from,
        &built,
        crate::draft::DraftFromSource::Forward {
            as_attachment: true,
        },
        headers.as_ref(),
        signature_of(account, params, email).as_deref(),
        body_param(params)?.as_deref(),
    )
    .map_err(|e| internal(format!("writing the draft of {name}: {e:#}")))?;
    created(account, &written.key, &draft, None)
}

/// The `body` of `draft.create`, `draft.reply` and `draft.forward`: text the
/// caller wrote before the draft existed, which goes where a person types it,
/// above the signature block (and the quote of a reply or a forward). Absent
/// or `null` is no text, and the draft is the one written without it.
fn body_param(params: &Value) -> Result<Option<String>, RpcError> {
    match params.get("body") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(body)) => Ok(Some(body.clone())),
        Some(_) => Err(invalid_params("body is the draft's text, a string")),
    }
}

/// The `headers` override of `draft.reply`, `draft.forward` (P5-U6) and
/// `draft.create` (#0131), which rewrites the built draft's `to`, `cc`, `bcc`
/// and `subject` in place.
///
/// Additive and absent by default, so every existing caller writes the draft
/// the builder derived. It exists for the compose wizard's forward, which asks
/// for the recipients and the subject *before* the draft is written and then
/// keeps them over the ones the builder derived: without it that flow would
/// have to build the draft through the daemon and then rewrite the file behind
/// its back.
///
/// All four keys are required once `headers` is present, and an empty string
/// clears the field, which is [`crate::draft::DraftRecipientEdit`]'s own
/// contract. A partial object is the caller disagreeing with themselves about
/// which fields the override covers.
fn recipient_headers(params: &Value) -> Result<Option<DraftRecipientEdit>, RpcError> {
    let headers = match params.get("headers") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(headers)) => headers,
        Some(_) => {
            return Err(invalid_params(
                "headers is an object of to, cc, bcc and subject",
            ))
        }
    };
    let field = |name: &str| {
        headers
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                invalid_params(format!(
                    "headers overrides all four of to, cc, bcc and subject; {name} is missing \
                     (send \"\" to clear it)"
                ))
            })
    };
    Ok(Some(DraftRecipientEdit {
        to: field("to")?,
        cc: field("cc")?,
        bcc: field("bcc")?,
        subject: field("subject")?,
    }))
}

/// The `result` of `draft.set_headers`: the draft's `to`, `cc`, `bcc` and
/// `subject` rewritten in place, and its signature block re-spliced when the
/// caller asks for it.
///
/// `headers` names the fields to change; a field it leaves out keeps what the
/// file has, and an empty string clears it. The body and every other
/// frontmatter key stay byte for byte, as [`crate::draft::rewrite_draft_recipients`]
/// keeps them. `splice_signature: true` replaces the signature block with the
/// one `signature` and `no_signature` select, resolved as `draft.create`
/// resolves them, and records the name in `signature:`; without it the body is
/// not touched.
///
/// The write is a change to the file like any other, so the watcher publishes
/// it as `draft.changed`, and on an account that mirrors its drafts the push
/// follows (#0143). A sent draft is refused.
fn set_headers(
    params: &Value,
    accounts: &[AccountConfig],
    email: &EmailSettings,
) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let name = account.name.clone();
    let row = resolve(&name, &addressed_one(params, &name)?)?;
    let draft = crate::draft::parse_email_draft(&row.path)
        .map_err(|_| refuse_unparseable(&name, &row.id, &row.path))?;
    let status = draft.frontmatter.status.to_string();
    if status == "sent" {
        return Err(RpcError {
            code: super::INVALID_PARAMS,
            message: "Cannot edit the headers of an already sent email".to_string(),
            data: Some(json!({"account": name, "id": row.id, "status": status})),
        });
    }
    let headers = match params.get("headers") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(headers)) => headers.clone(),
        Some(_) => {
            return Err(invalid_params(
                "headers is an object of any of to, cc, bcc and subject",
            ))
        }
    };
    let field = |key: &str, current: Option<&str>| -> Result<String, RpcError> {
        match headers.get(key) {
            None | Some(Value::Null) => Ok(current.unwrap_or_default().to_string()),
            Some(Value::String(value)) => Ok(value.clone()),
            Some(_) => Err(invalid_params(format!("headers.{key} is a string"))),
        }
    };
    let fm = &draft.frontmatter;
    let edit = DraftRecipientEdit {
        to: field("to", fm.to.as_deref())?,
        cc: field("cc", fm.cc.as_deref())?,
        bcc: field("bcc", fm.bcc.as_deref())?,
        subject: field("subject", Some(&fm.subject))?,
    };
    let splice = flag(params, "splice_signature")?;

    crate::draft::rewrite_draft_recipients(&row.path, &edit).map_err(|e| {
        internal(format!(
            "rewriting the headers of {}: {e:#}",
            row.path.display()
        ))
    })?;
    if splice {
        crate::draft::rewrite_draft_signature(
            &row.path,
            signature_of(account, params, email).as_deref(),
            named_signature(params),
        )
        .map_err(|e| {
            internal(format!(
                "rewriting the signature of {}: {e:#}",
                row.path.display()
            ))
        })?;
    }
    to_value(
        "draft.set_headers",
        &DraftLocation {
            account: name.clone(),
            id: row.id.clone(),
            selector: Selector::for_draft(&name, &row.id).to_string(),
            path: row.path.display().to_string(),
            status,
        },
    )
}

/// The answer of the methods that write a new draft, with the subject read
/// back from the file so it is the one written, override included.
///
/// The draft gets its `server_message_id` here, before its path goes out: a
/// client opens it in an editor at once, and a key the first push wrote would
/// land under that editor's buffer (PERSO-231).
fn created(
    account: &AccountConfig,
    id: &str,
    path: &Path,
    source: Option<DraftSource>,
) -> Result<Value, RpcError> {
    crate::draft_mirror::link_new_draft(account, path).map_err(|e| {
        internal(format!(
            "recording the server copy of {}: {e:#}",
            path.display()
        ))
    })?;
    let name = account.name.as_str();
    to_value(
        "a created draft",
        &DraftCreated {
            account: name.to_string(),
            id: id.to_string(),
            selector: Selector::for_draft(name, id).to_string(),
            path: path.display().to_string(),
            source,
            subject: crate::draft::parse_email_draft(path)
                .map(|draft| draft.frontmatter.subject)
                .unwrap_or_default(),
        },
    )
}

/// The `result` of `draft.discard`: one draft removed, or the `--sent` sweep.
///
/// A draft is local, so there is no server op and no backend: just the file and
/// the index row. `force` is required for an `approved` draft and for nothing
/// else, because an approved draft is a queued send and deleting it drops that
/// send; a `sent` draft needs none, since retiring one is the whole point of
/// the sweep. Both refusals are
/// [`crate::draft::delete_indexed_draft`]'s own sentences, verbatim.
///
/// An id that names no draft that parses may be the stem of a file that does
/// not, which `draft.list` reports as a skip under that stem, or the `id:`
/// line such a file still carries, as [`resolve`] finds it: that file is
/// retired the same way, with no status to guard, and answered under its stem
/// ([`discard_unparseable`]).
fn discard(
    params: &Value,
    accounts: &[AccountConfig],
    runtimes: &crate::daemon::server::RuntimeTable,
) -> Result<Value, RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let name = account.name.clone();

    // The sweep is a parameter of this method rather than a method of its own:
    // one verb over a set is the same verb. It names no draft, so a caller who
    // named one disagrees with themselves.
    if flag(params, "sent")? {
        for key in ["id", "selector", "force"] {
            if !matches!(params.get(key), None | Some(Value::Null)) {
                return Err(invalid_params(format!(
                    "a sent sweep clears every sent draft of an account and names none; \
                     {key} and sent are two different calls"
                )));
            }
        }
        return sweep(account, runtimes);
    }

    let force = flag(params, "force")?;
    let key = addressed_one(params, &name)?;
    let (rows, _, skipped) = crate::store::drafts::index_dir(&crate::config::drafts_dir(&name));
    let Some(row) = rows.into_iter().find(|row| row.id == key) else {
        return match unparseable_named(&skipped, &key) {
            Some(skip) => {
                let stem = skip
                    .path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or(key);
                discard_unparseable(&name, &stem, &skip.path)
            }
            None => Err(not_found(&name, &key)),
        };
    };
    let store = drafts_store(&name)?;
    let server_copy = server_copy_of(&row);
    crate::draft::delete_indexed_draft(&store, &name, &row, force)
        .map_err(|e| invalid_params(format!("{e:#}")))?;
    forget_server_copy(&store, account, &row.id, server_copy.as_deref(), runtimes);
    reindex(&store, &name);
    Ok(json!({
        "account": name,
        "id": row.id,
        "selector": Selector::for_draft(&name, &row.id).to_string(),
        // The status it was in, which is what was discarded: a client prints
        // one line either way, and a caller that cared about the difference
        // (an approved draft is a queued send) learns it from the answer.
        "status": row.status,
    }))
}

/// `draft.resolve` (PERSO-395): settle the drafts-mirror conflict of the
/// draft addressed, a conflict copy or the draft of exactly one, for the side
/// `keep` names ([`crate::draft_mirror::resolve`]).
///
/// Keeping the local text queues the delete of the draft's server copy and
/// the push of the copy, so a drain is asked for; keeping the server's text
/// only retires a file that was never pushed.
fn resolve_conflict(
    params: &Value,
    accounts: &[AccountConfig],
    runtimes: &crate::daemon::server::RuntimeTable,
) -> Result<Value, RpcError> {
    use crate::draft_mirror::resolve::{resolve, Keep, ResolveError};
    let account = configured(accounts, &string_param(params, "account")?)?;
    let name = account.name.clone();
    let key = addressed_one(params, &name)?;
    let word = string_param(params, "keep")?;
    let keep = Keep::from_word(&word).ok_or_else(|| {
        invalid_params(format!(
            "keep is local or server, the side of the conflict that stays; got {word:?}"
        ))
    })?;
    let store = drafts_store(&name)?;
    let resolved = resolve(&store, account, &key, keep).map_err(|e| match e {
        ResolveError::NotFound => not_found(&name, &key),
        ResolveError::Refused(sentence) => invalid_params(sentence),
        ResolveError::Failed(e) => internal(format!(
            "resolving the conflict of {}: {e:#}",
            Selector::for_draft(&name, &key)
        )),
    })?;
    if keep == Keep::Local {
        if let Some(runtime) = runtimes.get(&name) {
            runtime.request_drain();
        }
    }
    reindex(&store, &name);
    to_value(
        "draft.resolve",
        &mp_protocol::draft::DraftResolved {
            selector: Selector::for_draft(&name, &resolved.id).to_string(),
            account: name,
            id: resolved.id,
            path: resolved.path.display().to_string(),
            kept: keep.word().to_string(),
            dropped: resolved.dropped,
        },
    )
}

/// Whether `path` is the file a skip listed under `stem` names.
fn is_stem_of(path: &Path, stem: &str) -> bool {
    path.file_stem().is_some_and(|own| own == stem)
}

/// The `result` of `draft.discard` for a file that does not parse, named by
/// its stem: retired into `drafts/.retired/` with its `.html` companion, and
/// answered with the members of any discard. The file has no status, so
/// `status` is `invalid`, the word the watcher announces such a file with
/// (`draft.invalid`), which keeps the one answer shape every client decodes.
///
/// No server copy is forgotten: the `server_message_id` that names one lives
/// in the frontmatter that does not parse.
fn discard_unparseable(account: &str, stem: &str, path: &Path) -> Result<Value, RpcError> {
    let store = drafts_store(account)?;
    crate::draft::delete_unparseable_draft(&store, account, stem, path)
        .map_err(|e| invalid_params(format!("{e:#}")))?;
    reindex(&store, account);
    Ok(json!({
        "account": account,
        "id": stem,
        "selector": Selector::for_draft(account, stem).to_string(),
        "status": "invalid",
    }))
}

/// Every `sent` draft of one account: what went, and what stayed.
///
/// The sweep keeps going past a file it cannot remove, because one unremovable
/// draft is not a reason to leave the other nine behind; the survivors travel
/// with their own error so the client can print one line each before its
/// summary.
fn sweep(
    config: &AccountConfig,
    runtimes: &crate::daemon::server::RuntimeTable,
) -> Result<Value, RpcError> {
    let account = config.name.as_str();
    let store = drafts_store(account)?;
    // The scan first, so a draft written a millisecond ago is swept, and
    // through the index so the walk keeps the listing's order (newest
    // created first, ties by id).
    reindex(&store, account);
    let rows = crate::store::drafts::list(&store, account, Some("sent"))
        .map_err(|e| internal(format!("listing the sent drafts of {account}: {e:#}")))?;

    let mut cleared = 0u64;
    let mut kept = Vec::new();
    for row in &rows {
        let server_copy = server_copy_of(row);
        match crate::draft::delete_indexed_draft(&store, account, row, false) {
            Ok(()) => {
                forget_server_copy(&store, config, &row.id, server_copy.as_deref(), runtimes);
                cleared += 1
            }
            Err(e) => kept.push(json!({
                "id": row.id,
                "selector": Selector::for_draft(account, &row.id).to_string(),
                "error": format!("{e:#}"),
            })),
        }
    }
    reindex(&store, account);
    Ok(json!({"account": account, "cleared": cleared, "kept": kept}))
}

/// The `server_message_id` of the draft a row names, read before the file is
/// retired (#0143).
fn server_copy_of(row: &DraftRow) -> Option<String> {
    crate::draft::parse_email_draft(&row.path)
        .ok()
        .and_then(|draft| draft.frontmatter.server_message_id)
}

/// The drafts mirror's half of a discard (#0143): the draft's row goes, and
/// the delete of its server copy is queued and drained soon. Logged, never
/// the discard's error: the file has already left, and a copy left behind is
/// a draft whose file was retired, which the reconcile deletes.
fn forget_server_copy(
    store: &Store,
    account: &AccountConfig,
    id: &str,
    server_copy: Option<&str>,
    runtimes: &crate::daemon::server::RuntimeTable,
) {
    match crate::draft_mirror::push::forget_retired(store, account, id, server_copy) {
        Ok(true) => {
            if let Some(runtime) = runtimes.get(&account.name) {
                runtime.request_drain();
            }
        }
        Ok(false) => {}
        Err(e) => log::warn!(
            "[drafts] the server copy of {}/{id} was not queued for deletion: {e:#}",
            account.name
        ),
    }
}

/// The account's store, for the two things a discard needs one for: the
/// mid-send check [`crate::draft::delete_indexed_draft`] makes against the
/// outbox, and the index the removal has to leave consistent.
fn drafts_store(account: &str) -> Result<Store, RpcError> {
    // Not while the daemon is still opening it (PERSO-109).
    super::account::opened(account)?;
    Store::open(crate::config::store_path(account))
        .map_err(|e| internal(format!("opening the store of {account}: {e:#}")))
}

/// Re-index the drafts directory, best-effort.
///
/// The removal already happened and the watcher would notice on its own; this
/// is what keeps the next reader that goes through the index - `mp draft send`, the
/// TUI - from resolving a row whose file is gone.
fn reindex(store: &Store, account: &str) {
    let dir = crate::config::drafts_dir(account);
    if let Err(e) = crate::store::drafts::refresh(store, account, &dir) {
        log::warn!("[draft] could not refresh the drafts index of {account}: {e:#}");
    }
}

// ---------------------------------------------------------------------------
// Attachments
// ---------------------------------------------------------------------------

/// The draft a `draft.attach*` call names, as its row, refused with the
/// family's `-32010` when the file does not parse.
fn attachment_draft(
    params: &Value,
    accounts: &[AccountConfig],
) -> Result<(String, DraftRow), RpcError> {
    let account = configured(accounts, &string_param(params, "account")?)?;
    let row = resolve(&account.name, &addressed_one(params, &account.name)?)?;
    crate::draft::parse_email_draft(&row.path)
        .map_err(|_| refuse_unparseable(&account.name, &row.id, &row.path))?;
    Ok((account.name.clone(), row))
}

/// The `result` of the three: the list as the file has it now, each entry
/// resolved as the send path resolves it, against the daemon's home, with
/// whether it is a folder and the files the send attaches for it
/// (`draft::list_attachment_entry`). An entry that is empty after trimming
/// resolves to no path: it is listed with an empty `path` and as missing, so
/// a client shows it and `draft.detach` can remove it.
fn attachment_list(account: &str, row: &DraftRow) -> Result<Value, RpcError> {
    let draft = crate::draft::parse_email_draft(&row.path)
        .map_err(|_| refuse_unparseable(account, &row.id, &row.path))?;
    let dir = row.path.parent().unwrap_or(Path::new("/"));
    let home = crate::config::home_dir();
    let attachments = draft
        .frontmatter
        .attachments
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let listed = crate::draft::list_attachment_entry(&entry, dir, home.as_deref());
            DraftAttachment {
                index: index as u32,
                exists: listed.exists,
                folder: listed.folder,
                files: listed
                    .files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect(),
                path: listed
                    .path
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                entry,
            }
        })
        .collect();
    to_value(
        "a draft's attachments",
        &DraftAttachments {
            account: account.to_string(),
            id: row.id.clone(),
            path: row.path.display().to_string(),
            attachments,
        },
    )
}

/// `draft.attachments` `{account, id|selector}`.
fn attachments(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let (account, row) = attachment_draft(params, accounts)?;
    attachment_list(&account, &row)
}

/// `draft.attach` `{account, id|selector, path}`: the TUI prompt's checks,
/// then one more `attachments:` entry, stored as typed.
pub(super) fn attach(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let (account, row) = attachment_draft(params, accounts)?;
    let input = string_param(params, "path")?;
    crate::draft::attach_checked(&row.path, &input, crate::config::home_dir().as_deref())
        .map_err(|e| invalid_params(format!("{e:#}")))?;
    attachment_list(&account, &row)
}

/// `draft.detach` `{account, id|selector, index}`: entry `index` leaves the
/// list and the file it named stays where it is.
fn detach(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let (account, row) = attachment_draft(params, accounts)?;
    let index = params
        .get("index")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid_params("index is the entry's zero-based position"))?;
    crate::draft::remove_draft_attachment(&row.path, index as usize)
        .map_err(|e| invalid_params(format!("{e:#}")))?;
    attachment_list(&account, &row)
}

// ---------------------------------------------------------------------------
// Addressing
// ---------------------------------------------------------------------------

/// The configured account behind `name`, or `-32005` naming what was asked for.
///
/// Not [`super::account::ready_account`]: a drafts directory is local truth and
/// an account that has never synced still has one, so `mp draft list` answers about
/// it rather than refusing.
fn configured<'a>(
    accounts: &'a [AccountConfig],
    name: &str,
) -> Result<&'a AccountConfig, RpcError> {
    accounts
        .iter()
        .find(|account| account.name == name)
        .ok_or_else(|| RpcError {
            code: ErrorCode::AccountUnknown.code(),
            message: format!("no account named {name} is configured"),
            data: Some(json!({ "account": name })),
        })
}

/// The draft key the caller addressed, or `None` when it addressed none.
///
/// `id` is the key verbatim, `selector` is the grammar a user types, and both
/// at once is a caller who may disagree with themselves.
pub(super) fn addressed(params: &Value, account: &str) -> Result<Option<String>, RpcError> {
    let given = |key: &str| !matches!(params.get(key), None | Some(Value::Null));
    match (given("id"), given("selector")) {
        (true, true) => Err(invalid_params(
            "id and selector are two addresses; send exactly one",
        )),
        (false, false) => Ok(None),
        (true, false) => string_param(params, "id").map(Some),
        (false, true) => {
            let selector = string_param(params, "selector")?;
            crate::selector::parse_in(&selector, Namespace::Drafts, account, None)
                .map(|query| Some(query.key))
                .map_err(|e| invalid_params(format!("{e:#}")))
        }
    }
}

/// [`addressed`], for the two methods that address exactly one draft.
pub(super) fn addressed_one(params: &Value, account: &str) -> Result<String, RpcError> {
    addressed(params, account)?
        .ok_or_else(|| invalid_params("a draft is addressed by id or by selector; send one"))
}

/// The received message a reply or a forward is built from, and its canonical
/// selector.
///
/// `{id}` is `"<mailbox>/<uid>"`, the store's own key; `{row_id}` is the
/// `messages.id` a `message.list` row carries (P5-U4 added it to `message.get`
/// and P5-U6 adds it here, for the same reason: the TUI holds a `MessageRef`
/// and nothing else, #0050); `{selector, mailbox?}` is the grammar `mp draft reply`
/// takes from a user, resolved here because resolving one needs the store the
/// client no longer has. None is a caller who forgot, more than one is a caller
/// who may disagree with themselves, and every way of naming nothing is the
/// caller's parameter being wrong rather than the store failing.
fn address_received(
    source: &Value,
    store: &Store,
    account: &str,
) -> Result<(MessageRow, Selector), RpcError> {
    let given = |key: &str| !matches!(source.get(key), None | Some(Value::Null));
    if given("hit") {
        return Err(invalid_params(
            "a hit source is forwarded, not replied to; a server-only hit is replied to \
             through draft.create_from_message",
        ));
    }
    if given("row_id") {
        if given("id") || given("selector") {
            return Err(invalid_params(
                "row_id, id and selector are three addresses; send exactly one",
            ));
        }
        let row_id = source
            .get("row_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid_params("row_id is a messages.id, which is an integer"))?;
        let row = crate::store::read::find_by_id(store, row_id)
            .map_err(|e| internal(format!("reading message {row_id}: {e:#}")))?
            .ok_or_else(|| {
                invalid_params(format!("{account} holds no message with row id {row_id}"))
            })?;
        return with_own_selector(store, account, row);
    }
    match (given("id"), given("selector")) {
        (true, true) => Err(invalid_params(
            "id and selector are two addresses; send exactly one",
        )),
        (false, false) => Err(invalid_params(
            "a message is addressed by id, by row_id or by selector; send exactly one",
        )),
        (true, false) => {
            let id = string_param(source, "id")?;
            let malformed =
                || invalid_params(format!("id {id:?} is not a \"<mailbox>/<uid>\" message id"));
            let (mailbox, uid) = id.rsplit_once('/').ok_or_else(malformed)?;
            let uid: i64 = uid.parse().map_err(|_| malformed())?;
            let missing = || invalid_params(format!("{account} holds no message {mailbox}/{uid}"));
            let row = crate::store::read::find_row_by_uid(store, account, mailbox, uid)
                .map_err(|e| internal(format!("looking up {account}:{mailbox}/{uid}: {e:#}")))?
                .ok_or_else(missing)?;
            let row = crate::store::read::find_by_id(store, row)
                .map_err(|e| internal(format!("reading message {row}: {e:#}")))?
                .ok_or_else(missing)?;
            with_own_selector(store, account, row)
        }
        (false, true) => {
            let selector = string_param(source, "selector")?;
            let mailbox = source.get("mailbox").and_then(Value::as_str);
            let query = crate::selector::parse_in(&selector, Namespace::Received, account, mailbox)
                .map_err(|e| invalid_params(format!("{e:#}")))?;
            crate::selector::resolve_received(store, &query)
                .map_err(|e| invalid_params(format!("{e:#}")))
        }
    }
}

/// `row` and the selector of its own copy, UID included when its mailbox
/// holds a twin (PERSO-340), as a source addressed by selector is answered.
fn with_own_selector(
    store: &Store,
    account: &str,
    row: MessageRow,
) -> Result<(MessageRow, Selector), RpcError> {
    let selector = crate::selector::of_row(store, account, &row).map_err(|e| {
        internal(format!(
            "reading the copies of {account}:{}/{}: {e:#}",
            row.mailbox, row.uid
        ))
    })?;
    Ok((row, selector))
}

/// The row `key` names, from a scan of the account's drafts directory.
///
/// A file that does not parse has no `id:` and is listed under its stem
/// (`draft.list`'s `skipped`), so a key that is such a stem is refused with
/// `-32010` naming the line that stops the file (PERSO-359), rather than
/// missed as an id nothing resolves to: every method that addresses one draft
/// resolves through here, and the client that sent the stem is pointing at
/// the very row whose reason it wants to show.
///
/// A key that is no such stem may be the draft's own `id:`, which a file that
/// does not parse still carries as a line: read by its lines alone, as the
/// conflict resolve finds an unparsed original (PERSO-395), it is refused the
/// same way rather than answered "no match in the drafts index" for a draft
/// sitting in the folder (PERSO-298).
pub(super) fn resolve(account: &str, key: &str) -> Result<DraftRow, RpcError> {
    let (rows, _, skipped) = crate::store::drafts::index_dir(&crate::config::drafts_dir(account));
    if let Some(row) = rows.into_iter().find(|row| row.id == key) {
        return Ok(row);
    }
    match unparseable_named(&skipped, key) {
        Some(skip) => Err(refuse_unparseable(account, key, &skip.path)),
        None => Err(not_found(account, key)),
    }
}

/// The skipped file `key` names: the one whose stem it is, else the one whose
/// `id:` line carries it ([`has_id_line`]).
fn unparseable_named<'a>(skipped: &'a [SkippedDraft], key: &str) -> Option<&'a SkippedDraft> {
    skipped
        .iter()
        .find(|skip| is_stem_of(&skip.path, key))
        .or_else(|| skipped.iter().find(|skip| has_id_line(&skip.path, key)))
}

/// Whether the file at `path` carries `id` on its frontmatter's `id:` line,
/// read as text, for a file whose YAML does not parse.
fn has_id_line(path: &Path, id: &str) -> bool {
    std::fs::read(path).is_ok_and(|bytes| {
        crate::draft_mirror::reconcile::scanned_id(&String::from_utf8_lossy(&bytes)).as_deref()
            == Some(id)
    })
}

/// `-32602` for an id nothing resolves to, worded as the command has always
/// worded it and carrying the two fields a client matches on.
///
/// A draft that went out is not a wrong id (PERSO-317): a fully sent draft is
/// retired into `drafts/.retired/`, out of the scan every resolver reads, so
/// the miss looks there before it answers "no match", and a sent record with
/// the id gets [`already_sent`] instead. A draft the draft mirror retired
/// because its copy left the server's Drafts folder is not a wrong id either:
/// with no sent record of the id, it gets [`copy_gone`]. Every draft method
/// that resolves an id misses through here, so `mp draft path`, the preview, an
/// edit, a send and a discard all say the same.
fn not_found(account: &str, id: &str) -> RpcError {
    let retired = retired_records(account, id);
    let sent = retired
        .iter()
        .filter(|(_, record)| record.status == EmailStatus::Sent)
        .max_by(|(_, a), (_, b)| a.sent_at.cmp(&b.sent_at));
    if let Some((_, sent)) = sent {
        return already_sent(account, id, sent);
    }
    let gone = retired
        .iter()
        .filter(|(path, _)| crate::draft_mirror::reconcile::is_copy_gone(path))
        .min_by(|(a, _), (b, _)| a.cmp(b));
    if let Some((_, gone)) = gone {
        return copy_gone(account, id, gone);
    }
    RpcError {
        code: super::INVALID_PARAMS,
        message: format!("{:#}", crate::selector::draft_not_found(account, id)),
        data: Some(json!({"account": account, "id": id})),
    }
}

/// Every record in the retired drafts of `account` whose id is `id`, with its
/// path, whatever it was retired for.
///
/// A record that was neither sent nor retired by the mirror for a copy that
/// went, a draft discarded here, is no answer: its id keeps the plain
/// "no match".
fn retired_records(account: &str, id: &str) -> Vec<(PathBuf, EmailFrontmatter)> {
    let dir = crate::config::drafts_dir(account).join(crate::draft::RETIRED_DIR);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "md"))
        .filter_map(|path| {
            let record = crate::draft::parse_email_draft(&path).ok()?.frontmatter;
            (record.id.as_deref().map(str::trim) == Some(id)).then_some((path, record))
        })
        .collect()
}

/// `-32602` for a draft the draft mirror retired because its copy left the
/// server's Drafts folder (PERSO-317): it was sent or discarded from another
/// machine or mail client, and the mirror cannot tell which, so the answer
/// says both and names the server search of the account's sent mail that
/// tells them apart, by the draft's subject when it has one.
/// The subject goes in the same word as its flag, `--subject=<subject>`: as
/// a word of its own, a subject starting with `-` is read as a flag and the
/// command fails as printed.
/// `copy_gone: true` in the data tells the case apart from a plain miss.
fn copy_gone(account: &str, id: &str, record: &EmailFrontmatter) -> RpcError {
    let subject = record.subject.trim();
    let subject_arg = format!("--subject={subject}");
    let mut args = vec!["mail", "search", "-A", account, "--mailbox", "sent"];
    if !subject.is_empty() {
        args.push(&subject_arg);
    }
    let search = mp_core::mp_command::here(&args);
    RpcError {
        code: super::INVALID_PARAMS,
        message: format!(
            "the copy of {id} in {account}/drafts left the server's Drafts folder, \
             so it was sent or discarded from another machine or mail client; \
             `{search}` shows whether it went out"
        ),
        data: Some(json!({"account": account, "id": id, "copy_gone": true})),
    }
}

/// `-32602` for a draft that was already sent: when it went, and where its
/// sent copy is, as a selector when the store holds the copy and as the
/// `Message-ID` it went out with otherwise. `status: sent` in the data, as
/// the approval's refusal of a sent draft carries it.
fn already_sent(account: &str, id: &str, sent: &EmailFrontmatter) -> RpcError {
    let when = sent
        .sent_at
        .as_deref()
        .map(|at| {
            chrono::DateTime::parse_from_rfc3339(at)
                .map(|at| {
                    at.with_timezone(&chrono::Utc)
                        .format(" on %Y-%m-%d at %H:%M UTC")
                        .to_string()
                })
                .unwrap_or_else(|_| format!(" on {at}"))
        })
        .unwrap_or_default();
    let message_id = sent.message_id.as_deref();
    let copy = message_id.and_then(|message_id| sent_copy(account, message_id));
    let found = match (&copy, message_id) {
        (Some(copy), _) => format!("; its sent copy is {copy}, which `mp mail show` reads"),
        (None, Some(message_id)) => format!("; it went out as Message-ID {message_id}"),
        (None, None) => String::new(),
    };
    RpcError {
        code: super::INVALID_PARAMS,
        message: format!("{id} in {account}/drafts was already sent{when}{found}"),
        data: Some(json!({
            "account": account,
            "id": id,
            "status": "sent",
            "sent_at": sent.sent_at,
            "message_id": message_id,
            "sent_copy": copy.map(|copy| copy.to_string()),
        })),
    }
}

/// The selector of the account's sent copy of `message_id`, when its store
/// holds one: the row the send ingested into `sent`, named as a listing names
/// it, with its UID when the sent mailbox holds a second copy (PERSO-340).
/// `None` with no store to ask, or none holding the copy yet.
fn sent_copy(account: &str, message_id: &str) -> Option<Selector> {
    // Not while the daemon is still opening the store (PERSO-109), nor one
    // that is missing or does not open.
    if super::account::state_of(account) != super::account::STATE_READY {
        return None;
    }
    let store = Store::open(crate::config::store_path(account)).ok()?;
    // Every copy, stored with angle brackets or without.
    let rows = crate::store::read::find_by_message_id(&store, account, message_id).ok()?;
    let row = rows
        .iter()
        .find(|row| crate::reconcile::is_sent_copy(&row.mailbox))?;
    Some(
        crate::selector::of_row(&store, account, row).unwrap_or_else(|e| {
            log::warn!("[draft] the copies of sent message {}: {e:#}", row.id);
            Selector::for_message(account, row)
        }),
    )
}

/// `-32010`, carrying the diagnostics the watcher would have published: the
/// file is read again here rather than remembered, because the refusal is about
/// the file as it is now.
pub(super) fn refuse_unparseable(account: &str, id: &str, path: &Path) -> RpcError {
    let payload = DraftInvalid {
        account: account.to_string(),
        id: id.to_string(),
        path: path.display().to_string(),
        diagnostics: diagnostics_of(path),
    };
    let message = payload
        .diagnostics
        .first()
        .map(|diagnostic| match diagnostic.line {
            Some(line) => format!("line {line}: {}", diagnostic.message),
            None => diagnostic.message.clone(),
        })
        .unwrap_or_else(|| format!("{} will not parse", path.display()));
    RpcError {
        code: ErrorCode::DraftInvalid.code(),
        message,
        data: Some(
            serde_json::to_value(&payload).unwrap_or_else(|_| json!({"kind": KIND_DRAFT_INVALID})),
        ),
    }
}

/// The signature a written draft carries, resolved from the account's
/// configuration exactly as the client resolved it before this slice.
pub(super) fn signature_of(
    account: &AccountConfig,
    params: &Value,
    email: &EmailSettings,
) -> Option<String> {
    crate::config::body_signature(
        account,
        matches!(params.get("no_signature"), Some(Value::Bool(true))),
        params.get("signature").and_then(Value::as_str),
        email,
    )
}

/// The signature a writer's `signature` parameter names, unless
/// `no_signature` drops it.
fn named_signature(params: &Value) -> Option<&str> {
    if matches!(params.get("no_signature"), Some(Value::Bool(true))) {
        return None;
    }
    params
        .get("signature")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
}

/// An optional boolean parameter, absent and `null` both meaning `false`.
fn flag(params: &Value, name: &str) -> Result<bool, RpcError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(invalid_params(format!("{name} is a boolean"))),
    }
}

/// One typed result on the wire.
fn to_value<T: serde::Serialize>(what: &str, value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| internal(format!("serialising {what}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PERSO-340: a reply or a forward addressed by row or by
    /// `<mailbox>/<uid>` names its source by that copy's selector, UID
    /// included, when the mailbox holds a second copy of the Message-ID, as
    /// one addressed by that selector already did; the bare selector names
    /// both copies and resolves to neither.
    #[test]
    fn a_source_with_a_twin_is_named_by_its_own_copy_however_it_is_addressed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let raw = b"From: ada@example.org\r\nTo: me@example.org\r\nSubject: Twice\r\n\
            Message-ID: <twice@example.org>\r\nDate: Thu, 19 Nov 2026 10:00:00 +0000\r\n\
            Content-Type: text/plain\r\n\r\nThe same, twice.\r\n";
        let email = crate::parse::parse_rfc822_to_fetched_email(raw).unwrap();
        for uid in [1, 2] {
            crate::ingest::ingest_twin(
                &store,
                &blobs,
                &crate::ingest::IngestInput {
                    account: "work",
                    mailbox: "inbox",
                    uid,
                    email: &email,
                    raw: Some(raw),
                },
            );
        }
        for uid in [1, 2] {
            let expected = format!("mp://work/inbox/twice@example.org/{uid}");
            let row_id = crate::store::read::find_row_by_uid(&store, "work", "inbox", uid)
                .unwrap()
                .unwrap();
            for source in [
                json!({"row_id": row_id}),
                json!({"id": format!("inbox/{uid}")}),
                json!({"selector": expected}),
            ] {
                let (row, selector) = address_received(&source, &store, "work").unwrap();
                assert_eq!(row.uid, uid, "{source}");
                assert_eq!(selector.to_string(), expected, "{source}");
            }
        }
    }

    /// PERSO-247: the sent copy of a send is found when the store holds it
    /// without angle brackets beside a received copy stored with them.
    #[test]
    fn the_sent_copy_is_found_beside_a_copy_with_the_other_bracketing() {
        let _data = crate::config::test_env::TestDataDir::new();
        let store = Store::open(crate::config::store_path("work")).unwrap();
        let blobs = BlobStore::for_account("work");
        let raw = b"From: me@example.org\r\nTo: ada@example.org\r\nSubject: Sent\r\n\
            Message-ID: <sent@example.org>\r\nDate: Thu, 19 Nov 2026 10:00:00 +0000\r\n\
            Content-Type: text/plain\r\n\r\nSent once.\r\n";
        let email = crate::parse::parse_rfc822_to_fetched_email(raw).unwrap();
        for mailbox in ["inbox", "sent"] {
            crate::ingest::ingest_twin(
                &store,
                &blobs,
                &crate::ingest::IngestInput {
                    account: "work",
                    mailbox,
                    uid: 1,
                    email: &email,
                    raw: Some(raw),
                },
            );
        }
        store
            .conn()
            .execute(
                "UPDATE messages SET message_id = 'sent@example.org' WHERE mailbox = 'sent'",
                [],
            )
            .unwrap();
        let copy = sent_copy("work", "<sent@example.org>").expect("the sent copy");
        assert_eq!(copy.to_string(), "mp://work/sent/sent@example.org");
    }

    /// The already-sent answer labels its time UTC, so a `sent_at` written
    /// with another offset, as a hand-edited file may carry it, is converted
    /// rather than printed as its local wall time (PERSO-317).
    #[test]
    fn the_already_sent_answer_converts_an_offset_sent_at_to_utc() {
        let sent: EmailFrontmatter = serde_yaml::from_str(
            "id: abc123\nsubject: Hello\nstatus: sent\nsent_at: 2026-11-19T09:55:00+02:00\n",
        )
        .expect("a sent frontmatter");
        let refusal = already_sent("work", "abc123", &sent);
        assert_eq!(
            refusal.message,
            "abc123 in work/drafts was already sent on 2026-11-19 at 07:55 UTC"
        );
    }

    /// PERSO-317, the case that still failed live: a draft sent (or discarded)
    /// from another machine leaves the server's Drafts folder, and this
    /// machine's mirror retires its file as `drafts/.retired/<stem>.copy-gone.md`
    /// with the frontmatter untouched (`status: draft`, no `sent_at`, no
    /// `message_id`). `mp draft path` on its selector must not answer "no match",
    /// which reads as a wrong selector, nor "already sent", which the daemon
    /// cannot know: it says the copy left the Drafts folder, so the draft was
    /// sent or discarded elsewhere.
    ///
    /// The retirement is the mirror's own: a push into the fake Drafts folder,
    /// the copy removed behind the mirror's back, and two reconciles, the first
    /// a grace miss and the second the retirement.
    #[test]
    fn mp_path_on_a_draft_whose_copy_left_the_drafts_folder_says_so() {
        use crate::draft_mirror::folder::fake::FakeFolder;
        use crate::draft_mirror::push::{self, Mirror};
        use crate::draft_mirror::reconcile::reconcile;

        const ID: &str = "e1e165dc1b48d939";
        let _data = crate::config::test_env::TestDataDir::new();
        let account = AccountConfig {
            name: "tum".to_string(),
            default_from: "me@tum.de".to_string(),
            ..Default::default()
        };
        let drafts = crate::config::drafts_dir("tum");
        std::fs::create_dir_all(&drafts).expect("drafts dir");
        let store = Store::open(crate::config::store_path("tum")).expect("the store");
        let email = EmailSettings::default();
        let mirror = |now| Mirror {
            store: &store,
            account: &account,
            email: &email,
            now,
        };
        let draft = drafts.join("angebot.md");
        std::fs::write(
            &draft,
            format!(
                "---\nid: \"{ID}\"\nto: robin@example.com\nsubject: Angebot\n\
                 status: draft\n---\n\nHallo Robin\n"
            ),
        )
        .expect("the draft");
        let accounts = vec![account.clone()];
        let params = json!({"account": "tum", "selector": format!("mp://tum/drafts/{ID}")});
        assert!(
            path(&params, &accounts).is_ok(),
            "the draft resolves before its copy goes"
        );

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let mut folder = FakeFolder::default();
        runtime
            .block_on(push::push(&mirror(1), &mut folder, ID))
            .expect("the push");
        let uid = folder.live()[0].uid;
        folder.remove(uid);
        for _ in 0..2 {
            runtime
                .block_on(reconcile(&mirror(9000), &mut folder))
                .expect("the reconcile");
        }

        let retired = drafts
            .join(crate::draft::RETIRED_DIR)
            .join("angebot.copy-gone.md");
        assert!(!draft.exists(), "the draft left the drafts directory");
        let record = crate::draft::parse_email_draft(&retired)
            .unwrap_or_else(|e| panic!("the mirror retired {}: {e:#}", retired.display()))
            .frontmatter;
        assert_eq!(record.id.as_deref(), Some(ID));
        assert_eq!(
            record.status,
            EmailStatus::Draft,
            "the record keeps its status"
        );
        assert_eq!(record.sent_at, None);
        assert_eq!(record.message_id, None);

        let refusal = path(&params, &accounts).expect_err("a retired draft has no path");
        let message = &refusal.message;
        assert_eq!(refusal.code, super::super::INVALID_PARAMS, "{message}");
        assert!(
            !message.contains("no match for"),
            "a draft whose copy left the Drafts folder is not a wrong selector:\n{message}"
        );
        assert!(
            !message.contains("already sent"),
            "the daemon cannot know the draft was sent rather than discarded:\n{message}"
        );
        for fragment in [ID, "tum/drafts", "Drafts folder", "sent or discarded"] {
            assert!(
                message.contains(fragment),
                "the refusal says {fragment:?}:\n{message}"
            );
        }
    }

    /// The miss reads the retired records in one order (PERSO-317): a sent
    /// record of the id wins over a copy-gone one, a copy-gone one answers
    /// with the search of the sent mail by its subject (quoted for a shell,
    /// or the bare listing without one), and a draft discarded here, retired
    /// under its own name, keeps the plain "no match".
    #[test]
    fn the_draft_miss_reads_sent_then_copy_gone_then_no_match() {
        let _data = crate::config::test_env::TestDataDir::new();
        let accounts = vec![AccountConfig {
            name: "tum".to_string(),
            default_from: "me@tum.de".to_string(),
            ..Default::default()
        }];
        let retired = crate::config::drafts_dir("tum").join(crate::draft::RETIRED_DIR);
        std::fs::create_dir_all(&retired).expect("the retired dir");
        let record = |name: &str, id: &str, subject: &str, status: &str| {
            std::fs::write(
                retired.join(name),
                format!(
                    "---\nid: \"{id}\"\nsubject: \"{subject}\"\nstatus: {status}\n---\n\nHallo\n"
                ),
            )
            .expect("a retired record");
        };
        let refusal = |id: &str| {
            path(&json!({"account": "tum", "selector": id}), &accounts)
                .expect_err("a retired draft has no path")
        };

        record("angebot.copy-gone.md", "aaa111", "Robin's offer", "draft");
        let gone = refusal("aaa111");
        assert_eq!(gone.code, super::super::INVALID_PARAMS);
        assert_eq!(
            gone.message,
            "the copy of aaa111 in tum/drafts left the server's Drafts folder, \
             so it was sent or discarded from another machine or mail client; \
             `mp mail search -A tum --mailbox sent '--subject=Robin'\\''s offer'` \
             shows whether it went out"
        );
        assert_eq!(
            gone.data,
            Some(json!({"account": "tum", "id": "aaa111", "copy_gone": true}))
        );

        record("notiz.copy-gone-2.md", "bbb222", "", "approved");
        assert!(
            refusal("bbb222")
                .message
                .ends_with("`mp mail search -A tum --mailbox sent` shows whether it went out"),
            "a draft with no subject names the listing of the sent mail"
        );

        record("angebot.md", "aaa111", "Robin's offer", "sent");
        let sent = refusal("aaa111");
        assert!(sent.message.contains("already sent"), "{}", sent.message);
        assert_eq!(sent.data.as_ref().unwrap()["status"], "sent");

        record("verworfen.md", "ccc333", "Verworfen", "draft");
        for id in ["ccc333", "ddd444"] {
            let miss = refusal(id);
            assert_eq!(
                miss.message,
                format!("{:#}", crate::selector::draft_not_found("tum", id))
            );
            assert_eq!(miss.data, Some(json!({"account": "tum", "id": id})));
        }
    }

    /// The search a copy-gone answer names carries the subject in the same
    /// word as its flag (PERSO-317): a subject that starts with `-`, read as
    /// a word of its own, is a flag to `mp`'s parser, which refuses it, so
    /// the command would fail as printed. The parser lives in the binary and
    /// the repo has no shell splitter, so the printed string is the check.
    #[test]
    fn the_copy_gone_search_keeps_a_dash_subject_with_its_flag() {
        let _data = crate::config::test_env::TestDataDir::new();
        let accounts = vec![AccountConfig {
            name: "tum".to_string(),
            default_from: "me@tum.de".to_string(),
            ..Default::default()
        }];
        let retired = crate::config::drafts_dir("tum").join(crate::draft::RETIRED_DIR);
        std::fs::create_dir_all(&retired).expect("the retired dir");
        std::fs::write(
            retired.join("rechnung.copy-gone.md"),
            "---\nid: \"eee555\"\nsubject: \"- Rechnung\"\nstatus: draft\n---\n\nHallo\n",
        )
        .expect("a retired record");

        let gone = path(&json!({"account": "tum", "selector": "eee555"}), &accounts)
            .expect_err("a retired draft has no path");
        assert!(
            gone.message
                .ends_with("`mp mail search -A tum --mailbox sent '--subject=- Rechnung'` shows whether it went out"),
            "the subject stays one word with its flag:\n{}",
            gone.message
        );

        std::fs::write(
            retired.join("angebot.copy-gone.md"),
            "---\nid: \"fff666\"\nsubject: \"Angebot\"\nstatus: draft\n---\n\nHallo\n",
        )
        .expect("a retired record");
        let plain = path(&json!({"account": "tum", "selector": "fff666"}), &accounts)
            .expect_err("a retired draft has no path");
        assert!(
            plain.message.ends_with(
                "`mp mail search -A tum --mailbox sent '--subject=Angebot'` shows whether it went out"
            ),
            "every subject takes the one form:\n{}",
            plain.message
        );
    }

    /// `w` on a search hit the store does not hold is `draft.forward` with
    /// the hit as its source, inline: the draft carries the message's
    /// attachment, as a forward from the mail list does (PERSO-217).
    #[tokio::test]
    async fn the_inline_forward_of_a_server_only_hit_carries_its_attachment() {
        const RAW: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: me@example.com\r\n\
Subject: Report\r\n\
Date: Wed, 12 Nov 2025 09:00:00 +0100\r\n\
Message-ID: <report@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
The report is attached.\r\n\
--outer\r\n\
Content-Type: application/pdf\r\n\
Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--outer--\r\n";

        let data = tempfile::tempdir().expect("tempdir");
        let _data = crate::config::test_env::DataDirOverride::set(data.path());
        let account = AccountConfig {
            name: "tum".to_string(),
            ..Default::default()
        };
        // A ready account with no row for the hit, which is a server-only hit.
        let store_file = crate::config::store_path(&account.name);
        std::fs::create_dir_all(store_file.parent().expect("a parent")).expect("account dir");
        drop(Store::open(&store_file).expect("the store"));
        let accounts = vec![account];

        let (fetcher, _) = crate::daemon::server_copies::tests::counting(RAW);
        let copies = crate::daemon::server_copies::ServerCopies::new(fetcher);
        let server = super::super::message_eml::ServerLeg {
            secrets: Default::default(),
            copies: &copies,
        };
        let params = json!({
            "account": "tum",
            "source": {"hit": {"message_id": "<report@example.com>", "mailbox": "inbox"}},
            "headers": {"to": "bob@example.com", "cc": "", "bcc": "", "subject": "FW: Report"},
        });

        let created = forward_hit_inline(&params, &accounts, &EmailSettings::default(), server)
            .await
            .expect("the forward of a server-only hit is written");

        let path = Path::new(created["path"].as_str().expect("path"));
        let draft = crate::draft::parse_email_draft(path).expect("the draft parses");
        let attachments = draft.frontmatter.attachments.unwrap_or_default();
        let names: Vec<String> = attachments
            .iter()
            .map(|a| {
                Path::new(a)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["report.pdf"], "the forward carries the attachment");
        assert_eq!(
            std::fs::read(&attachments[0]).expect("the carried part"),
            b"%PDF-1.4\n"
        );
    }
}
