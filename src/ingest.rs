//! Store-only ingest: fetched message to one `messages` row plus its blobs.
//!
//! This is the only writer on the receive path, and it writes no `.md`.
//! Everything a fetched message carries ends up in exactly two places: the
//! per-account `store.sqlite3` row and the content-addressed blob store.
//!
//! ## Bodies, and the HTML the Graph path would otherwise lose
//!
//! Every message stores its plain-text body as a `body` blob. An IMAP message
//! also stores the RFC822 bytes as a `raw` blob, so any richer rendition can be
//! re-derived from them. Graph never returns RFC822, so its HTML part is
//! stored as an `html` blob instead; without it the HTML the sender wrote is
//! gone the moment the message is ingested.
//!
//! ## Transaction shape
//!
//! Blob *files* are written before the transaction opens and blob *references*
//! are taken inside it, which is the contract documented on
//! [`BlobStore::acquire`](crate::store::BlobStore::acquire): an unreferenced
//! blob file is a harmless orphan that a sweep reclaims, while a row pointing
//! at a missing blob is a hole in the read path. One transaction per message,
//! so a crash leaves whole messages behind, never half of one.
//!
//! ## Identity, and what re-ingest does
//!
//! Identity is `(account, mailbox, uid)`. Re-ingesting the same UID is an
//! UPSERT on that unique constraint: the row keeps its `id`, its thread
//! assignment and any local-only state, and blob references are re-pointed
//! only for the kinds whose content actually changed (new references are
//! acquired before old ones are released, so a hash shared by both versions
//! never touches zero and never gets unlinked mid-transaction).
//!
//! After a UIDVALIDITY reset the same message reappears under a new UID. The
//! non-unique `messages_message_id` index finds the prior row in the same
//! mailbox, and ingest updates its `uid` in place rather than inserting a
//! second row, so the thread assignment and the blob references survive the
//! renumbering.
//!
//! That rebind is gated by a [`RebindPolicy`] the caller supplies (#0112).
//! Taken unconditionally it also swallows the case a server-as-truth mirror
//! has to be able to hold: a mailbox carrying several server-side copies of
//! one `Message-ID`. Each copy would land on the same row and flip its `uid`
//! to whichever copy was ingested last, so the other copies are absent from
//! the skip list on the next pass, are reported new, are downloaded in full,
//! and rebind the row back, forever.
//!
//! ## Synthesised Message-ID
//!
//! A message with no `Message-ID` header gets `sha256-<hex16>@local.invalid`,
//! where `<hex16>` is the first 16 lowercase hex characters of a SHA-256 over
//! bytes that are fixed as follows, so the same message always synthesises the
//! same id:
//!
//! - when the ingest holds the raw RFC822 bytes (every IMAP fetch), the digest
//!   is over those bytes exactly as they came off the wire;
//! - when it does not (the Graph path never returns RFC822), the digest is
//!   over the canonical envelope string
//!   `from \n to \n cc \n subject \n date \n body_text`, UTF-8, with `cc`
//!   rendered as the empty string when absent and no trailing newline.
//!
//! ## FTS
//!
//! `messages_fts` is contentless with `contentless_delete=1` (see the schema
//! doc comment), so there is nothing to rebuild from and ingest maintains the
//! index explicitly: delete the previous entry by rowid, insert the new one,
//! both inside the message's transaction. The trigram index beside it
//! (`messages_fts_tri`, PERSO-276) is written the same way in the same
//! transaction, through [`crate::store::fts`].
//!
//! The delete needs the rowid and nothing else, which is what fixes the #0037
//! known issue: while the index was external-content, undoing an entry meant
//! replaying the *old* column values, and re-ingest of a message whose
//! previous body blob had been evicted could not produce them, so it skipped
//! the delete and left the row indexed twice.

use anyhow::{Context, Result};
use log::{info, warn};
use rusqlite::{Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use crate::parse::FetchedEmail;
use crate::store::blobs::BlobHash;
use crate::store::{BlobStore, Store};
use crate::timing::TimingSpan;
use crate::types::MessageFlags;

/// How many characters of the body are kept in the `snippet` column.
const SNIPPET_CHARS: usize = 200;

/// One message handed to [`ingest_message`].
#[derive(Clone, Copy)]
pub struct IngestInput<'a> {
    pub account: &'a str,
    pub mailbox: &'a str,
    /// IMAP UID, or the synthetic uid the Graph path derives from the Graph
    /// message id (see [`graph_uid`]).
    pub uid: i64,
    /// The parsed message.
    pub email: &'a FetchedEmail,
    /// Raw RFC822 bytes when the backend has them (IMAP); `None` for Graph,
    /// whose API never returns the original MIME.
    pub raw: Option<&'a [u8]>,
}

/// The threading signals the raw bytes do not carry, which a backend hands
/// ingest itself (PERSO-147, PERSO-211).
///
/// An IMAP message carries `In-Reply-To` and `References` in its raw bytes and
/// ingest reads them from there; Graph returns no raw message, so its download
/// asks for the two headers (as the MAPI properties behind them) and for the
/// message's `conversationId`, and passes them here. A Gmail message has its
/// bytes and, beside them, the id of the Gmail thread it is in, which is all
/// its hints hold ([`ThreadHints::conversation`]). The headers stay the
/// primary signal, so a Graph row and an IMAP row of one conversation thread
/// alike; `conversation_id` is the fallback for a message whose headers name
/// no stored row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadHints {
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// The server's conversation id, Graph's `conversationId` or Gmail's
    /// `X-GM-THRID` in decimal, the empty string when the server was asked
    /// and named none (see `messages.conversation_id` in the schema).
    pub conversation_id: Option<String>,
}

impl ThreadHints {
    /// The hints of a message whose bytes carry its headers and whose server
    /// answered `conversation_id` beside them; `None` when nobody asked.
    pub fn conversation(conversation_id: Option<&str>) -> Option<ThreadHints> {
        conversation_id.map(|conversation| ThreadHints {
            conversation_id: Some(conversation.to_string()),
            ..ThreadHints::default()
        })
    }
}

/// What ingest did with one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestOutcome {
    /// `messages.id` of the row that now holds the message.
    pub row_id: i64,
    /// The `Message-ID`, synthesised when the header was missing.
    pub message_id: String,
    /// Thread the message was assigned to.
    pub thread_id: String,
    /// True when a new row was inserted, false when an existing row was updated.
    pub inserted: bool,
    /// True when the row was found through the `message_id` index under a
    /// different UID: a locally moved row reaching its destination, or a
    /// UIDVALIDITY reset absorbed.
    pub uid_rebound: bool,
    /// The stored rows this ingest moved from one conversation to another:
    /// the message's own row when it had no thread before, its other copies
    /// and the stored replies gathered into its thread (D3h).
    pub rethreaded: Vec<Rethreaded>,
    /// Whether what a flat list row shows of the message changed: always
    /// for a new or rebound row, and for a row rewritten in place only when
    /// a listed column did ([`listed_fingerprint`]). A pass that fetches a
    /// row another pass already wrote rewrites it unchanged, and publishes
    /// no `list.patch` for it (D3i).
    pub listed_changed: bool,
    /// The row this ingest unbound from the UID because it held another
    /// message, by `messages.id` and `Message-ID`: still in the mailbox, on
    /// its `-id` sentinel, so its list key changed (D3i, row 14b of D3e).
    pub unbound: Option<(i64, String)>,
}

impl IngestOutcome {
    /// The listed changes of this ingest into `mailbox`, in commit order: the
    /// row a squatting UID left, the message's own row when it is new or a
    /// listed column changed, and the stored rows it moved into its thread.
    pub fn listed(&self, mailbox: &str) -> Vec<crate::sync::Listed> {
        use crate::sync::{Listed, ListedChange};
        let unbound = self.unbound.iter().map(|(id, message_id)| Listed {
            id: *id,
            message_id: message_id.clone(),
            mailbox: mailbox.to_string(),
            change: ListedChange::Updated,
            thread: None,
        });
        let own = self.listed_changed.then(|| Listed {
            id: self.row_id,
            message_id: self.message_id.clone(),
            mailbox: mailbox.to_string(),
            change: if self.inserted {
                ListedChange::Inserted
            } else {
                ListedChange::Updated
            },
            thread: None,
        });
        let rethreaded = self.rethreaded.iter().map(|moved| Listed {
            id: moved.id,
            message_id: moved.message_id.clone(),
            mailbox: moved.mailbox.clone(),
            change: ListedChange::Rethreaded,
            thread: Some(moved.from.clone()),
        });
        unbound.chain(own).chain(rethreaded).collect()
    }
}

/// A stored row an ingest moved into another conversation, as the
/// `conversation.patch` of the change names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rethreaded {
    /// `messages.id`.
    pub id: i64,
    /// The row's `Message-ID`.
    pub message_id: String,
    /// The mailbox the row is in.
    pub mailbox: String,
    /// The conversation key the row had before: its `thread_id`, else its
    /// `Message-ID`.
    pub from: String,
}

/// Whether ingest may move an existing row onto the UID being ingested.
///
/// The `message_id` fallback exists to absorb a UIDVALIDITY reset; the policy
/// is how a caller that knows what the server currently holds keeps it from
/// absorbing a duplicate copy as well (#0112).
pub enum RebindPolicy<'a> {
    /// Any candidate may be rebound: the behaviour ingest always had, and what
    /// every caller that cannot say what the server holds gets.
    Always,
    /// A candidate may be rebound only when the UID it is parked on is not one
    /// the server is currently listing for this mailbox.
    ///
    /// The set holds server UIDs only, so the two locally written UID shapes
    /// are rebindable by construction and need no special case: the `-id` move
    /// sentinel ([`crate::store::write`]) is negative, and the synthetic
    /// [`graph_uid`] is a 63-bit hash no `u32` listing can contain.
    UnlessListed(&'a std::collections::HashSet<i64>),
}

impl RebindPolicy<'_> {
    /// Whether a candidate row parked on `candidate_uid` may be rebound.
    fn permits(&self, candidate_uid: i64) -> bool {
        match self {
            RebindPolicy::Always => true,
            RebindPolicy::UnlessListed(listed) => !listed.contains(&candidate_uid),
        }
    }
}

/// The blob kinds a message row can reference.
const KIND_BODY: &str = "body";
const KIND_HTML: &str = "html";
const KIND_RAW: &str = "raw";
const KIND_ATTACHMENT: &str = "attachment";

/// A blob reference about to be written for one message.
struct BlobRef {
    kind: &'static str,
    ordinal: i64,
    hash: BlobHash,
    filename: Option<String>,
    size: u64,
    /// What an `attachment` reference records about its part (PERSO-165);
    /// `None` for every other kind, which leaves both columns `NULL`.
    inline: Option<InlineMark>,
}

impl BlobRef {
    /// The reference `planned` becomes once its bytes are stored as `hash`.
    fn of(planned: &PlannedRef<'_>, hash: BlobHash) -> Self {
        BlobRef {
            kind: planned.kind,
            ordinal: planned.ordinal,
            hash,
            filename: planned.filename.clone(),
            size: planned.bytes.len() as u64,
            inline: planned.inline.clone(),
        }
    }
}

/// A blob reference of one message before its bytes are stored: what
/// [`BlobRef`] records, and the bytes whose hash it will name.
struct PlannedRef<'a> {
    kind: &'static str,
    ordinal: i64,
    filename: Option<String>,
    inline: Option<InlineMark>,
    bytes: &'a [u8],
}

impl<'a> PlannedRef<'a> {
    /// A reference that is no attachment: the body, the raw message or the
    /// HTML part.
    fn part(kind: &'static str, bytes: &'a [u8]) -> Self {
        PlannedRef {
            kind,
            ordinal: 0,
            filename: None,
            inline: None,
            bytes,
        }
    }
}

/// The blob references of one message, in the order a row records them: the
/// body, then the raw message or, with none, the HTML part, then the
/// attachments ([`attachment_plan`]).
fn planned_refs<'a>(input: &IngestInput<'a>) -> Vec<PlannedRef<'a>> {
    let email = input.email;
    let mut planned = vec![PlannedRef::part(KIND_BODY, email.body_text.as_bytes())];
    match (input.raw, email.html_body.as_deref()) {
        (Some(raw), _) => planned.push(PlannedRef::part(KIND_RAW, raw)),
        // No RFC822 to fall back on (the Graph path), so the HTML part is
        // kept as its own blob: it is the body the sender actually wrote,
        // and the plain-text rendition beside it is a downgrade the read
        // path should not be forced to display (#0038).
        (None, Some(html)) => planned.push(PlannedRef::part(KIND_HTML, html.as_bytes())),
        (None, None) => {}
    }
    planned.extend(attachment_plan(
        email.html_body.as_deref(),
        email.calendar_ics.as_deref(),
        &email.attachments,
    ));
    planned
}

/// The blob files of one message, written, synced and renamed into place,
/// waiting for the transaction that writes the message's row
/// ([`stage_blobs`], [`ingest_listed_staged`]).
pub struct StagedBlobs<'a> {
    input: IngestInput<'a>,
    refs: Vec<BlobRef>,
    /// The bytes of each of `refs`, in its order, to write a file again that
    /// is gone by the time the row commits.
    bytes: Vec<&'a [u8]>,
}

impl StagedBlobs<'_> {
    /// The UID of the message whose blobs these are.
    pub fn uid(&self) -> i64 {
        self.input.uid
    }
}

/// Write the blob files of every message of `inputs` at once, and answer one
/// result per message in their order: its blobs, durable on disk, or the
/// first error that left one of them unwritten.
///
/// The sync engine stages a whole batch this way before it commits any of
/// its rows, so the batch's `fsync`s wait on the disk together
/// ([`BlobStore::write_many`]) instead of one message's after the other's.
/// Every file is synced and renamed into place by the time this returns,
/// which keeps ingest's rule: a row commits only after every blob it
/// references is durable.
pub fn stage_blobs<'a>(
    blobs: &BlobStore,
    inputs: &[IngestInput<'a>],
) -> Vec<Result<StagedBlobs<'a>>> {
    let plans: Vec<Vec<PlannedRef<'a>>> = inputs.iter().map(planned_refs).collect();
    let items: Vec<&[u8]> = plans.iter().flatten().map(|p| p.bytes).collect();
    let mut written = blobs.write_many(&items).into_iter();
    inputs
        .iter()
        .zip(plans)
        .map(|(input, plan)| {
            let hashes: Vec<Result<BlobHash>> = written.by_ref().take(plan.len()).collect();
            let mut refs = Vec::with_capacity(plan.len());
            for (planned, hash) in plan.iter().zip(hashes) {
                refs.push(BlobRef::of(planned, hash?));
            }
            Ok(StagedBlobs {
                input: *input,
                refs,
                bytes: plan.iter().map(|p| p.bytes).collect(),
            })
        })
        .collect()
}

/// The most raw bytes the sync engine parses and stages at once, a message
/// larger than this being a stage of its own ([`stage_ranges`]).
///
/// A batch's messages are parsed and their blobs staged a stage at a time,
/// and a stage's parsed copies are dropped before the next is parsed, so
/// beside the batch's raw bytes ingest holds at most one stage's parsed
/// bytes: one large message, as when every message was parsed and written
/// on its own, or a few small ones whose fsyncs still wait together. Twenty
/// messages of typical size fit in one stage.
pub const STAGE_BYTES: usize = 8 << 20;

/// Split items weighing `weights` into consecutive stages of at most
/// `budget` in total, an item heavier than `budget` alone in its own; one
/// range of indices per stage, in order, covering every item.
pub fn stage_ranges(
    weights: impl IntoIterator<Item = usize>,
    budget: usize,
) -> Vec<std::ops::Range<usize>> {
    let mut stages = Vec::new();
    let (mut start, mut held) = (0, 0);
    let mut end = 0;
    for weight in weights {
        if end > start && held + weight > budget {
            stages.push(start..end);
            (start, held) = (end, 0);
        }
        held += weight;
        end += 1;
    }
    if end > start {
        stages.push(start..end);
    }
    stages
}

/// The `content_id` and `is_inline` columns of one attachment reference.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InlineMark {
    /// The part's `Content-ID`, normalised ([`crate::parse::normalize_cid`]).
    content_id: Option<String>,
    /// Whether the part is an inline image ([`crate::parse::is_inline_image`]).
    is_inline: bool,
}

impl InlineMark {
    /// The mark of one attachment of a message whose HTML body, lowered, is
    /// `html_lower`.
    fn of(html_lower: Option<&str>, att: &crate::parse::AttachmentData) -> Self {
        InlineMark {
            content_id: att
                .content_id
                .as_deref()
                .map(crate::parse::normalize_cid)
                .filter(|cid| !cid.is_empty()),
            is_inline: crate::parse::is_inline_image(
                html_lower,
                att.content_id.as_deref(),
                &att.filename,
                &att.content,
            ),
        }
    }

    /// The mark of a reference that is no inline part: the iMIP sidecar, or
    /// an attachment the server names with no id.
    fn none() -> Self {
        InlineMark {
            content_id: None,
            is_inline: false,
        }
    }
}

/// Insert one blob reference of `row_id`, with its inline columns.
fn insert_blob_ref(tx: &Connection, row_id: i64, r: &BlobRef) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO message_blobs
            (message_row, kind, ordinal, hash, filename, size, content_id, is_inline)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(rusqlite::params![
        row_id,
        r.kind,
        r.ordinal,
        r.hash.as_str(),
        r.filename,
        r.size as i64,
        r.inline.as_ref().and_then(|m| m.content_id.as_deref()),
        r.inline.as_ref().map(|m| m.is_inline as i64),
    ])
    .context("recording a blob reference")?;
    Ok(())
}

/// Whether a message whose attachment references are `refs` has an
/// attachment the user would call one, `claimed` being whether its attachment
/// list was worth storing ([`FetchedEmail::has_attachments`]) and `server`
/// what the server itself said ([`FetchedEmail::server_has_attachments`]).
///
/// An inline image is part of the body, so a message whose only parts are
/// signature logos has none (PERSO-165). With no attachment reference at all
/// `claimed` stands: on the Graph path that is a fetch that failed or listed
/// nothing storable, and the claim is what keeps the row an attachment repair
/// candidate. With references, the server's own claim counts beside them:
/// Graph's `hasAttachments` is already false for an inline-only message, so
/// a true one means a real attachment exists even when it is an attached
/// Outlook item or a cloud link the store never holds and the only stored
/// part is an inline logo.
fn has_real_attachments(claimed: bool, server: Option<bool>, refs: &[BlobRef]) -> bool {
    let mut attachments = refs.iter().filter(|r| r.kind == KIND_ATTACHMENT).peekable();
    if attachments.peek().is_none() {
        return claimed;
    }
    server == Some(true) || attachments.any(|r| !r.inline.as_ref().is_some_and(|m| m.is_inline))
}

/// Ingest one message into the store.
///
/// Writes every blob file first, then does all database work in a single
/// transaction. See the module docs for the identity and FTS contracts.
pub fn ingest_message(
    store: &Store,
    blobs: &BlobStore,
    input: &IngestInput<'_>,
) -> Result<IngestOutcome> {
    ingest_message_with_policy(store, blobs, input, &RebindPolicy::Always)
}

/// [`ingest_message`], with the caller stating which rows the `message_id`
/// fallback may rebind (#0112).
///
/// A second entry point rather than a field on [`IngestInput`]: the struct is
/// built at some thirty call sites and exactly one of them, the sync engine,
/// holds a server listing to decide with. The engine itself goes through
/// [`ingest_listed`], which adds the one other question its listing raises.
pub fn ingest_message_with_policy(
    store: &Store,
    blobs: &BlobStore,
    input: &IngestInput<'_>,
    rebind: &RebindPolicy<'_>,
) -> Result<IngestOutcome> {
    ingest_message_threaded(store, blobs, input, rebind, None)
}

/// [`ingest_message_with_policy`], with the threading signals the raw bytes
/// do not carry: all of them on a backend that has no raw message
/// (PERSO-147), the server's conversation id on one that has (PERSO-211).
///
/// The raw bytes win when there are any: `hints` supplies `In-Reply-To` and
/// `References` only to a message ingested without them, and its
/// `conversation_id` to every message. A third entry point rather than a
/// field on [`IngestInput`], for the reason the second one is: the Graph pull
/// is the one caller that has the signals.
pub fn ingest_message_threaded(
    store: &Store,
    blobs: &BlobStore,
    input: &IngestInput<'_>,
    rebind: &RebindPolicy<'_>,
    hints: Option<&ThreadHints>,
) -> Result<IngestOutcome> {
    ingest_guarded(store, blobs, input, rebind, hints, None)
}

/// A listed message ingest refused to write as a new row, because its
/// `Message-ID` left the mailbox locally while the listing was being taken
/// (PERSO-240, [`ingest_listed`]).
///
/// Returned as the error of [`ingest_listed`], so a caller tells it from a
/// failure with `downcast_ref`: it is no failure, and must not count as one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Departed {
    pub uid: i64,
    pub message_id: String,
}

impl std::fmt::Display for Departed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "UID {} holds {}, which a local move or delete took out of this mailbox while \
             the server was listing it",
            self.uid, self.message_id
        )
    }
}

impl std::error::Error for Departed {}

/// [`ingest_message_with_policy`], for a caller whose listing may be older
/// than the store's own moves and deletes (PERSO-240).
///
/// `departed` answers, for the message's `Message-ID`, whether the listed copy
/// may be one a local move or delete is taking out of this mailbox, with a
/// server half that may not have landed when the listing was taken
/// ([`crate::sync::departures::Watch`], which also knows the copy's UID). A
/// message that would be written as a new row and departed is that copy: it
/// is refused with [`Departed`] and nothing is written.
///
/// The question is asked inside the ingest transaction, after the row lookups
/// it decides on: a departure journals itself before it commits its row
/// change, so lookups that no longer find the row always meet an answer that
/// knows why. An existing row and a rebind are never refused, and a refused
/// copy that really is another one is ingested by the first pass whose
/// listing postdates the departure.
///
/// Both sync paths ingest through it: the engine's (IMAP), with no `hints`
/// but a Gmail message's thread id (PERSO-211), and the Graph pass's
/// (PERSO-245), with the threading signals its download hands over
/// ([`ingest_message_threaded`]).
pub fn ingest_listed(
    store: &Store,
    blobs: &BlobStore,
    input: &IngestInput<'_>,
    rebind: &RebindPolicy<'_>,
    hints: Option<&ThreadHints>,
    departed: &dyn Fn(&str) -> bool,
) -> Result<IngestOutcome> {
    ingest_guarded(store, blobs, input, rebind, hints, Some(departed))
}

/// The one ingest every entry point above shares.
fn ingest_guarded(
    store: &Store,
    blobs: &BlobStore,
    input: &IngestInput<'_>,
    rebind: &RebindPolicy<'_>,
    hints: Option<&ThreadHints>,
    departed: Option<&dyn Fn(&str) -> bool>,
) -> Result<IngestOutcome> {
    let mut span = ingest_span(input);
    // Blob files first: outside the transaction, idempotent, content-addressed.
    let staged = stage_blobs(blobs, std::slice::from_ref(input))
        .pop()
        .unwrap_or_else(|| Err(anyhow::anyhow!("no blobs were staged")))?;
    span.mark("blobs_written");
    commit_staged(store, blobs, staged, rebind, hints, departed, &mut span)
}

/// The timing span of one message's ingest.
fn ingest_span(input: &IngestInput<'_>) -> TimingSpan {
    TimingSpan::with_context(
        "store_ingest",
        format!("{}/{}#{}", input.account, input.mailbox, input.uid),
    )
}

/// [`ingest_listed`], for a message whose blob files [`stage_blobs`] has
/// already written: only the transaction that writes its row is left.
///
/// A blob file a commit earlier in the batch has removed since, because it
/// released the file's last reference, is written again before this one
/// opens its transaction, so the row never commits over a missing file.
pub fn ingest_listed_staged(
    store: &Store,
    blobs: &BlobStore,
    staged: StagedBlobs<'_>,
    rebind: &RebindPolicy<'_>,
    hints: Option<&ThreadHints>,
    departed: &dyn Fn(&str) -> bool,
) -> Result<IngestOutcome> {
    let mut span = ingest_span(&staged.input);
    commit_staged(
        store,
        blobs,
        staged,
        rebind,
        hints,
        Some(departed),
        &mut span,
    )
}

/// The row half of every ingest: check the staged files are still there,
/// then write the row and its references in one transaction.
fn commit_staged(
    store: &Store,
    blobs: &BlobStore,
    staged: StagedBlobs<'_>,
    rebind: &RebindPolicy<'_>,
    hints: Option<&ThreadHints>,
    departed: Option<&dyn Fn(&str) -> bool>,
    span: &mut TimingSpan,
) -> Result<IngestOutcome> {
    let StagedBlobs { input, refs, bytes } = staged;
    let input = &input;
    for (r, bytes) in refs.iter().zip(bytes) {
        if !blobs.contains(&r.hash) {
            blobs.write(bytes)?;
        }
    }
    let message_id = resolve_message_id(input.email, input.raw);

    let (in_reply_to, references) = match input.raw {
        Some(raw) => threading_headers(raw),
        None => hints
            .map(|h| (h.in_reply_to.clone(), h.references.clone()))
            .unwrap_or((None, None)),
    };
    let conversation_id = hints.and_then(|h| h.conversation_id.as_deref());

    // From the connection's statement cache, as every statement of
    // `ingest_in_tx` is: a sync runs them all once per message.
    let tx = store
        .cached_transaction()
        .context("opening ingest transaction")?;
    let (outcome, unreferenced) = ingest_in_tx(
        store.conn(),
        blobs,
        input,
        &message_id,
        &Threading {
            in_reply_to: &in_reply_to,
            references: &references,
            conversation_id,
        },
        &refs,
        &Gates { rebind, departed },
    )?;
    tx.commit().context("committing ingest transaction")?;
    unreferenced.remove();
    span.mark("committed");

    Ok(outcome)
}

/// Put back the body blob the retention sweep evicted from `row_id`, given
/// the body re-derived or downloaded again (PERSO-205); `true` when it was
/// stored.
///
/// Stored only when `body` hashes to the row's own `body_blob`, so the store
/// returns to the state ingest left it in and invents nothing: a body that
/// reads differently (a parser that changed since, a server copy rendered
/// another way) is shown to the reader and not kept. Nothing else on the row
/// moves, neither its flags nor its thread nor its FTS entry, which the sweep
/// never touched; a full re-ingest would rewrite the flags from a copy that
/// may predate a local change the server has not acknowledged yet.
///
/// The sweep deleted the `blobs` row with the file and kept every
/// `message_blobs` reference, so the row comes back with one reference per
/// `message_blobs` row naming the hash (a twin in another mailbox shares it),
/// which is the count a later re-ingest releases from. A `blobs` row still
/// there, a file lost some other way, keeps its count. The restored body
/// counts against the store's cap like any blob and a later sweep may evict
/// it again.
pub fn restore_body(store: &Store, blobs: &BlobStore, row_id: i64, body: &str) -> Result<bool> {
    let hash = BlobHash::of(body.as_bytes());
    let recorded: Option<String> = store
        .conn()
        .query_row(
            "SELECT body_blob FROM messages WHERE id = ?1",
            [row_id],
            |row| row.get(0),
        )
        .optional()
        .context("reading the body hash")?
        .flatten();
    if recorded.as_deref() != Some(hash.as_str()) {
        return Ok(false);
    }
    // The file first, as ingest writes it: a file with no row is an orphan a
    // rebuild reclaims, a row with no file a hole the read path degrades.
    // The read that sent the reader here may have found a file whose bytes
    // no longer hash to its name, so the stored file is compared, not only
    // its length.
    blobs.repair(body.as_bytes())?;
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the body restore transaction")?;
    let references: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM message_blobs WHERE hash = ?1",
            [hash.as_str()],
            |row| row.get(0),
        )
        .context("counting the body's references")?;
    if references > 0 {
        tx.execute(
            "INSERT INTO blobs (hash, size, refcount) VALUES (?1, ?2, ?3)
             ON CONFLICT (hash) DO NOTHING",
            rusqlite::params![hash.as_str(), body.len() as i64, references],
        )
        .context("recording the restored body blob")?;
    }
    tx.commit()
        .context("committing the body restore transaction")?;
    Ok(true)
}

/// Write the attachment blob files of one message and return their references,
/// ordinals from 0: the iMIP sidecar first, then every attachment in order.
/// Shared by [`ingest_message`] and [`attach_missing_attachments`], so a
/// repaired message carries exactly the references a first ingest would have.
/// `html` is the message's HTML body, which decides which attachments are its
/// inline images (PERSO-165).
fn attachment_refs(
    blobs: &BlobStore,
    html: Option<&str>,
    calendar_ics: Option<&[u8]>,
    attachments: &[crate::parse::AttachmentData],
) -> Result<Vec<BlobRef>> {
    let plan = attachment_plan(html, calendar_ics, attachments);
    let items: Vec<&[u8]> = plan.iter().map(|p| p.bytes).collect();
    plan.iter()
        .zip(blobs.write_many(&items))
        .map(|(planned, hash)| Ok(BlobRef::of(planned, hash?)))
        .collect()
}

/// The attachment references of one message before their bytes are stored,
/// as [`attachment_refs`] writes them.
fn attachment_plan<'a>(
    html: Option<&str>,
    calendar_ics: Option<&'a [u8]>,
    attachments: &'a [crate::parse::AttachmentData],
) -> Vec<PlannedRef<'a>> {
    let html_lower = html.map(str::to_ascii_lowercase);
    let mut planned = Vec::new();
    let mut ordinal = 0i64;
    if let Some(ics) = calendar_ics {
        // The iMIP payload is an attachment blob like any other, under the
        // sidecar name the rest of the codebase already knows it by, so the
        // read path can find an invite without re-walking the MIME tree.
        planned.push(PlannedRef {
            kind: KIND_ATTACHMENT,
            ordinal,
            filename: Some(crate::parse::CALENDAR_SIDECAR_NAME.to_string()),
            inline: Some(InlineMark::none()),
            bytes: ics,
        });
        ordinal += 1;
    }
    for att in attachments {
        planned.push(PlannedRef {
            kind: KIND_ATTACHMENT,
            ordinal,
            filename: Some(att.filename.clone()),
            inline: Some(InlineMark::of(html_lower.as_deref(), att)),
            bytes: &att.content,
        });
        ordinal += 1;
    }
    planned
}

/// The threading signals of one message, as [`ingest_in_tx`] writes them.
struct Threading<'a> {
    in_reply_to: &'a Option<String>,
    references: &'a Option<String>,
    /// `None` leaves the column as it is on an update and `NULL` on an insert.
    /// An update handed the raw bytes, of a row that keeps its thread, does
    /// not write it either: it leaves a `NULL` as it is, and turns an empty
    /// string into `NULL` when this is an id ([`ingest_in_tx`], step 2).
    conversation_id: Option<&'a str>,
}

/// What the caller lets [`ingest_in_tx`] do with a message the store holds no
/// row for on its UID: rebind a row found by `Message-ID` ([`RebindPolicy`]),
/// and write a new one ([`ingest_listed`]).
struct Gates<'a, 'b> {
    rebind: &'a RebindPolicy<'b>,
    departed: Option<&'a dyn Fn(&str) -> bool>,
}

/// The database half of [`ingest_message`], so the transaction boundary stays
/// visible in one place. Answers, beside the outcome, the blob files the
/// replaced version held alone, for the caller to remove once `tx`, the
/// connection the caller's transaction is open on, commits.
///
/// Every statement goes through `prepare_cached`, here and in what it calls:
/// a sync runs them all once per message, and would otherwise compile some
/// twenty statements for each.
fn ingest_in_tx(
    tx: &Connection,
    blobs: &BlobStore,
    input: &IngestInput<'_>,
    message_id: &str,
    threading: &Threading<'_>,
    refs: &[BlobRef],
    gates: &Gates<'_, '_>,
) -> Result<(IngestOutcome, crate::store::Unreferenced)> {
    let Gates { rebind, departed } = *gates;
    let email = input.email;
    let Threading {
        in_reply_to,
        references,
        conversation_id,
    } = *threading;

    // 1. Find the row this message belongs in: by identity first, then
    //    through the message_id index (UIDVALIDITY reset). Its id and its
    //    thread are all that is carried forward; the old envelope values are
    //    not needed anywhere since the FTS delete became rowid-only.
    let existing: Option<(i64, Option<String>, String)> = tx
        .prepare_cached(
            "SELECT id, thread_id, message_id
             FROM messages WHERE account = ?1 AND mailbox = ?2 AND uid = ?3",
        )?
        .query_row((input.account, input.mailbox, input.uid), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()
        .context("looking up the message by identity")?;

    // The slot is this message's only when the row on it carries the same
    // Message-ID. A UIDVALIDITY reset renumbers the mailbox, so the UID can
    // come back on a row that holds a different message: that row is unbound
    // to its `-id` sentinel (as `unbind_rows_on_uids` does) and follows its own
    // message when that is refetched, and this message looks up its own row.
    //
    // Parked on the sentinel, the row is outside the prune (`vanished_uids`
    // reads only `uid > 0`): if its message has left the server too, the row
    // stays in the listing until something rebinds or deletes it. That is the
    // cost `unbind_rows_on_uids` already accepts for the same sentinel (see its
    // doc comment, and `a_reset_leaves_a_row_alone_when_the_new_listing_has_no_
    // uid_for_it` in `sync::engine`), taken here for the same reason: a row on
    // a UID that holds another message would otherwise be overwritten.
    let mut unbound = None;
    let existing = match existing {
        Some((id, thread, stored)) if stored.is_empty() || stored == message_id => {
            Some((id, thread))
        }
        Some((squatter, _, stored)) => {
            tx.prepare_cached("UPDATE messages SET uid = ?2 WHERE id = ?1")?
                .execute((squatter, -squatter))
                .context("unbinding the row that held another message's UID")?;
            warn!(
                "UID {} in '{}/{}' now holds {} but row {squatter} on it holds {}; \
                 unbound that row so it follows its own message",
                input.uid, input.account, input.mailbox, message_id, stored
            );
            unbound = Some((squatter, stored));
            None
        }
        None => None,
    };

    let mut uid_rebound = false;
    let existing = match existing {
        Some(found) => Some(found),
        None => {
            let by_mid = rebindable_row(tx, input, message_id, rebind)?;
            uid_rebound = by_mid.is_some();
            by_mid
        }
    };

    // The listing this UID came from may predate a local move or delete of
    // its message out of this mailbox (PERSO-240): see `ingest_listed`. The
    // transaction is dropped, so the squatter unbind above goes with it.
    if existing.is_none() && departed.is_some_and(|departed| departed(message_id)) {
        return Err(Departed {
            uid: input.uid,
            message_id: message_id.to_string(),
        }
        .into());
    }

    // 2. Thread assignment: an existing row keeps the thread it was put in,
    //    a new one inherits from its parent and otherwise starts its own.
    //    A row given a thread here gathers its copies and replies once it
    //    is written (step 3).
    let (thread_id, resolved) = match existing.as_ref().and_then(|(_, thread)| thread.clone()) {
        Some(thread) => (thread, None),
        None => {
            let (thread, source) = resolve_thread_id(
                tx,
                input.account,
                message_id,
                in_reply_to,
                references,
                conversation_id,
            )?;
            (thread, Some(source))
        }
    };
    // A row that keeps its thread was not threaded by the conversation id
    // this ingest brings. An ingest handed the raw bytes beside a
    // conversation id is a download from Gmail, and it leaves such a row
    // owed to the Gmail re-thread, which finds its rows by a `NULL`
    // conversation ([`rethread_candidates_by_uid`]) and runs in the same
    // pass once the mailbox is closed (PERSO-211). A `NULL` the row holds
    // stays: a row an older build stored, bound again by a renumbered
    // mailbox's download. An empty string becomes `NULL` when the download
    // brings an id: the re-thread settled the row by a UID that did not
    // name its message, one the old numbering had given it, and the server
    // has now named its thread.
    //
    // The test is on what this ingest was handed, not on what the row
    // holds. Every ingest that brings a Graph conversation id is handed no
    // bytes, Graph's downloads having none, so it writes the id as it did
    // before Gmail rows carried one (PERSO-147); the one ingest of a Graph
    // account that has bytes, the outbox's Sent copy, brings no id, and
    // changes neither a `NULL` nor an empty string.
    let leaves_unasked = input.raw.is_some()
        && existing
            .as_ref()
            .is_some_and(|(_, thread)| thread.is_some());

    let date_sort = date_sort_for(&email.date);
    let snippet = snippet_for(&email.body_text);
    let flags = email.flags.to_flag_string();
    let body_blob = refs
        .iter()
        .find(|r| r.kind == KIND_BODY)
        .map(|r| r.hash.as_str().to_string());
    let raw_blob = refs
        .iter()
        .find(|r| r.kind == KIND_RAW)
        .map(|r| r.hash.as_str().to_string());
    let size: i64 = input
        .raw
        .map(|r| r.len() as i64)
        .unwrap_or_else(|| refs.iter().map(|r| r.size as i64).sum());
    let has_attachments =
        has_real_attachments(email.has_attachments, email.server_has_attachments, refs);

    // What the list shows of a row rewritten in place, to tell an unchanged
    // rewrite from one a client must hear about.
    let listed_before = match existing.as_ref() {
        Some((id, _)) if !uid_rebound => Some(listed_fingerprint(tx, *id)?),
        _ => None,
    };

    // 3. Write the row.
    let row_id = match existing.as_ref() {
        Some((id, _)) => {
            tx.prepare_cached(
                "UPDATE messages SET
                    uid = ?2, message_id = ?3, from_ = ?4, to_ = ?5, cc = ?6, subject = ?7,
                    date_sort = ?8, date_display = ?9, flags = ?10, in_reply_to = ?11,
                    references_ = ?12, thread_id = ?13, snippet = ?14, has_attachments = ?15,
                    body_blob = ?16, raw_blob = ?17, size = ?18, reply_to = ?19, bcc = ?20,
                    conversation_id = CASE
                        WHEN ?22 AND (
                            conversation_id IS NULL
                            OR (conversation_id = '' AND ?21 <> '')
                        ) THEN NULL
                        ELSE COALESCE(?21, conversation_id)
                    END
                 WHERE id = ?1",
            )?
            .execute(rusqlite::params![
                id,
                input.uid,
                message_id,
                email.from,
                email.to,
                email.cc,
                email.subject,
                date_sort,
                email.date,
                flags,
                in_reply_to,
                references,
                thread_id,
                snippet,
                has_attachments as i64,
                body_blob,
                raw_blob,
                size,
                email.reply_to,
                email.bcc,
                conversation_id,
                leaves_unasked,
            ])
            .context("updating the message row")?;
            *id
        }
        None => {
            tx.prepare_cached(
                "INSERT INTO messages (
                    account, mailbox, uid, message_id, from_, to_, cc, subject,
                    date_sort, date_display, flags, in_reply_to, references_, thread_id,
                    snippet, has_attachments, body_blob, raw_blob, size, reply_to, bcc,
                    conversation_id
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                    ?17, ?18, ?19, ?20, ?21, ?22
                 )",
            )?
            .execute(rusqlite::params![
                input.account,
                input.mailbox,
                input.uid,
                message_id,
                email.from,
                email.to,
                email.cc,
                email.subject,
                date_sort,
                email.date,
                flags,
                in_reply_to,
                references,
                thread_id,
                snippet,
                has_attachments as i64,
                body_blob,
                raw_blob,
                size,
                email.reply_to,
                email.bcc,
                conversation_id,
            ])
            .context("inserting the message row")?;
            tx.last_insert_rowid()
        }
    };
    let mut rethreaded = Vec::new();
    if let Some(source) = resolved {
        // A stored row without a thread was its own conversation, keyed by
        // its Message-ID, and joins the one resolved for it.
        if existing.is_some() {
            rethreaded.push(Rethreaded {
                id: row_id,
                message_id: message_id.to_string(),
                mailbox: input.mailbox.to_string(),
                from: message_id.to_string(),
            });
        }
        rethreaded.extend(gather_into_thread(
            tx,
            input.account,
            row_id,
            message_id,
            in_reply_to.as_deref(),
            &thread_id,
            source,
        )?);
    }

    // 4. Remove the previous FTS entry. A contentless-delete index undoes an
    //    entry from its rowid alone, so this holds whatever became of the old
    //    body blob (see the module docs). Unconditional: a rowid that carries
    //    no entry is a no-op delete.
    crate::store::fts::unindex(tx, row_id).context("removing the previous FTS row")?;

    // 5. Re-point blob references. Acquire first, release second: a hash that
    //    both versions share must never pass through refcount zero, because
    //    `release` then deletes its `blobs` row and hands its file over for
    //    removal after the commit. The files the old version held alone go
    //    only once this transaction has committed.
    let previous = load_blob_refs(tx, row_id)?;
    for r in refs {
        blobs.acquire(tx, &r.hash, r.size)?;
    }
    tx.prepare_cached("DELETE FROM message_blobs WHERE message_row = ?1")?
        .execute([row_id])
        .context("clearing the previous blob references")?;
    for r in refs {
        insert_blob_ref(tx, row_id, r)?;
    }
    let mut unreferenced = crate::store::Unreferenced::default();
    for hash in previous {
        unreferenced.absorb(blobs.release(tx, &hash)?);
    }

    // 6. Index the new content, in the word and the trigram index.
    crate::store::fts::index(tx, row_id, &email.subject, &email.from, &email.body_text)
        .context("inserting the FTS row")?;

    let listed_changed = match listed_before {
        Some(before) => listed_fingerprint(tx, row_id)? != before,
        None => true,
    };
    Ok((
        IngestOutcome {
            row_id,
            message_id: message_id.to_string(),
            thread_id,
            inserted: existing.is_none(),
            uid_rebound,
            rethreaded,
            listed_changed,
            unbound,
        },
        unreferenced,
    ))
}

/// Every column of `row_id` a flat list row is built from, in one string:
/// its key (the UID, and the `Message-ID` its twins are found by), sender,
/// recipients, subject, date and order, flags, attachment flag and invite
/// badge. Two equal strings are two equal list rows.
fn listed_fingerprint(tx: &Connection, row_id: i64) -> Result<String> {
    tx.prepare_cached(
        "SELECT quote(uid) || '|' || quote(message_id) || '|' || quote(from_) || '|'
             || quote(to_) || '|' || quote(subject) || '|' || quote(date_sort) || '|'
             || quote(date_display) || '|' || quote(flags) || '|' || quote(has_attachments)
             || '|' || EXISTS (SELECT 1 FROM message_blobs b
                               WHERE b.message_row = messages.id AND b.kind = 'attachment'
                                 AND b.filename = ?2)
         FROM messages WHERE id = ?1",
    )?
    .query_row((row_id, crate::parse::CALENDAR_SIDECAR_NAME), |row| {
        row.get(0)
    })
    .context("reading what the list shows of the row")
}

/// The row the `message_id` index offers for this UID to rebind onto, or
/// `None` when the message owes a row of its own.
///
/// Eligibility is part of candidate *selection*, and that is the whole point.
/// Filtering after `ORDER BY id LIMIT 1` would keep answering with the
/// lowest-id row once that row became ineligible, so a mailbox holding several
/// copies of one `Message-ID` would decline every rebind after the first and
/// strand the remaining rows on whatever UID they were parked on. A row parked
/// on the negative move sentinel is never pruned ([`crate::imap_client`] skips
/// only `uid > 0`), so nothing would ever come back for it.
///
/// The ineligible set is not pushed into the SQL as a `NOT IN`: it is the
/// server's whole UID listing, thousands of values on a large mailbox and well
/// past what a bound-parameter list may carry. The candidate set is the other
/// way round, one row per copy the mailbox holds, so it is read in preference
/// order and the first eligible row wins. `ORDER BY (uid >= 0), id` is that
/// preference: a row waiting on the move sentinel is always rebindable and is
/// offered ahead of one parked on a number the server may still be using.
fn rebindable_row(
    tx: &Connection,
    input: &IngestInput<'_>,
    message_id: &str,
    rebind: &RebindPolicy<'_>,
) -> Result<Option<(i64, Option<String>)>> {
    let mut stmt = tx
        .prepare_cached(REBINDABLE_ROW_SQL)
        .context("preparing the message_id index lookup")?;
    let mut rows = stmt
        .query((input.account, input.mailbox, message_id))
        .context("looking up the message through the message_id index")?;
    let mut declined: Option<i64> = None;
    while let Some(row) = rows
        .next()
        .context("reading a message_id index candidate")?
    {
        let id: i64 = row.get(0)?;
        let thread: Option<String> = row.get(1)?;
        let uid: i64 = row.get(2)?;
        if rebind.permits(uid) {
            return Ok(Some((id, thread)));
        }
        declined.get_or_insert(uid);
    }
    if let Some(uid) = declined {
        warn!(
            "Not rebinding UID {} in '{}/{}' onto the row on UID {}: the server still lists \
             that UID, so {} is a second copy and gets its own row",
            input.uid, input.account, input.mailbox, uid, message_id
        );
    }
    Ok(None)
}

/// The candidates [`rebindable_row`] reads, in its preference order.
///
/// The unary `+` keeps the planner off every index that starts with
/// `(account, mailbox)`: with no statistics it rates such an index as good as
/// `messages_message_id` and walks the whole mailbox, once per new message,
/// which made a first sync quadratic. A Message-ID has a handful of copies,
/// so sorting them costs nothing. `+` rather than `INDEXED BY` so a store
/// missing the index still ingests, by a scan, instead of failing.
const REBINDABLE_ROW_SQL: &str = "SELECT id, thread_id, uid
             FROM messages
             WHERE +account = ?1 AND +mailbox = ?2 AND message_id = ?3
             ORDER BY (uid >= 0), id";

/// Every blob hash currently referenced by a message row.
fn load_blob_refs(tx: &Connection, row_id: i64) -> Result<Vec<BlobHash>> {
    let mut stmt = tx.prepare_cached("SELECT hash FROM message_blobs WHERE message_row = ?1")?;
    let rows = stmt.query_map([row_id], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for hash in rows {
        match BlobHash::parse(&hash?) {
            Ok(h) => out.push(h),
            Err(e) => warn!("[ingest] ignoring unparseable blob reference: {e:#}"),
        }
    }
    Ok(out)
}

/// The thread a new message joins: its parent's thread when `In-Reply-To` or
/// a `References` entry (nearest ancestor first) resolves to a row in this
/// account, else the thread of a row that shares its server conversation id
/// (Graph's `conversationId`, Gmail's thread id), else `None`, which
/// [`ingest_in_tx`] answers with a new thread rooted at the message's own
/// Message-ID.
///
/// The headers come first so that one conversation threads the same whatever
/// backend brought each of its messages: a Graph row, an IMAP row and the
/// outbox's own Sent row all agree on `Message-ID`s, and only the rows of a
/// Graph or a Gmail account carry a conversation id (PERSO-147, PERSO-211).
/// The conversation is what threads a parent that arrives after its reply
/// when they share one; when they do not, the parent gathers the reply
/// ([`gather_into_thread`]).
fn resolve_thread_id(
    tx: &Connection,
    account: &str,
    message_id: &str,
    in_reply_to: &Option<String>,
    references: &Option<String>,
    conversation_id: Option<&str>,
) -> Result<(String, ThreadSource)> {
    if let Some(thread) = thread_from_headers(tx, account, in_reply_to, references)? {
        return Ok((thread, ThreadSource::Headers));
    }
    Ok(
        match thread_from_conversation(tx, account, conversation_id, None)? {
            Some(thread) => (thread, ThreadSource::Conversation),
            None => (message_id.to_string(), ThreadSource::Own),
        },
    )
}

/// What gave a new row its thread ([`resolve_thread_id`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadSource {
    /// The stored ancestor its headers name.
    Headers,
    /// A stored row of its server conversation.
    Conversation,
    /// Nothing: it roots a thread at its own Message-ID.
    Own,
}

/// Move into `thread`, the one the row `row_id` of `message_id` was just
/// given, the stored rows its headers link to it and that sit elsewhere
/// (PERSO-363).
///
/// A message is stored once per folder that lists it, and a copy stored
/// before the parent its headers name can only follow the conversation or
/// root a thread of its own, Gmail's thread id and Exchange's
/// `conversationId` both being free to file a reply apart from its parent.
/// Two moves undo that, so the order folders are synced in does not decide
/// the thread:
///
/// - A row that followed the headers takes along its earlier copies whose
///   `In-Reply-To` agrees with its own or is unknown.
/// - The first copy of a message, or one that followed the headers, gathers
///   the stored rows whose `In-Reply-To` names it, and theirs in turn: the
///   parent that arrives after its reply takes the reply into its thread.
///
/// Only those rows move, never the rest of the thread they sat in: a stranger
/// that shares the reply's conversation stays where it is. A copy whose
/// `In-Reply-To` names another parent means the Message-ID was reused by
/// another message; it stays, and the replies naming that Message-ID, which
/// could answer either, stay too.
///
/// `+account` in [`COPIES_SQL`] and [`MOVE_COPIES_SQL`]: without statistics
/// the planner prefers `messages_in_reply_to (account, …)` to
/// `messages_message_id` and walks every row of the account, once per
/// message (see [`REBINDABLE_ROW_SQL`]).
///
/// Returns the rows it moved, each with the conversation it left.
fn gather_into_thread(
    tx: &Connection,
    account: &str,
    row_id: i64,
    message_id: &str,
    in_reply_to: Option<&str>,
    thread: &str,
    source: ThreadSource,
) -> Result<Vec<Rethreaded>> {
    let mut rethreaded = Vec::new();
    let (copies, reused): (i64, bool) = tx
        .prepare_cached(COPIES_SQL)?
        .query_row(
            rusqlite::params![account, message_id, row_id, in_reply_to],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .context("reading a message's other copies")?;
    let follows_headers = source == ThreadSource::Headers;
    if follows_headers && copies > 0 {
        // The copies the update moves, read first: the update cannot say
        // which conversation each left.
        let mut stmt = tx
            .prepare_cached(MOVED_COPIES_SQL)
            .context("preparing the moved copies lookup")?;
        let moved = stmt
            .query_map(
                rusqlite::params![account, message_id, row_id, in_reply_to, thread],
                rethreaded_from_sql,
            )
            .context("reading a message's copies leaving their thread")?
            .collect::<rusqlite::Result<Vec<_>>>()
            .context("reading a message's copies leaving their thread")?;
        rethreaded.extend(moved);
        tx.prepare_cached(MOVE_COPIES_SQL)?
            .execute(rusqlite::params![
                account,
                message_id,
                row_id,
                in_reply_to,
                thread
            ])
            .context("moving a message's earlier copies into its thread")?;
    }
    if reused || !(follows_headers || copies == 0) {
        return Ok(rethreaded);
    }
    let mut parents = vec![message_id.to_string()];
    while let Some(parent) = parents.pop() {
        let replies: Vec<Rethreaded> = {
            let mut stmt = tx
                .prepare_cached(
                    "SELECT id, message_id, mailbox, thread_id FROM messages
                     WHERE account = ?1 AND in_reply_to = ?2 AND thread_id IS NOT ?3",
                )
                .context("preparing the stored replies lookup")?;
            let rows = stmt
                .query_map((account, parent.as_str(), thread), rethreaded_from_sql)
                .context("reading the stored replies to a message")?
                .collect::<rusqlite::Result<_>>()
                .context("reading the stored replies to a message")?;
            rows
        };
        for reply in replies {
            tx.prepare_cached("UPDATE messages SET thread_id = ?2 WHERE id = ?1")?
                .execute(rusqlite::params![reply.id, thread])
                .context("moving a stored reply into its parent's thread")?;
            parents.push(reply.message_id.clone());
            rethreaded.push(reply);
        }
    }
    Ok(rethreaded)
}

/// A row of `SELECT id, message_id, mailbox, thread_id`, about to leave its
/// conversation.
fn rethreaded_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<Rethreaded> {
    let message_id: String = row.get(1)?;
    let thread: Option<String> = row.get(3)?;
    Ok(Rethreaded {
        id: row.get(0)?,
        from: thread.unwrap_or_else(|| message_id.clone()),
        message_id,
        mailbox: row.get(2)?,
    })
}

/// How many other rows of the account carry the Message-ID, and whether one
/// of them answers another parent than `?4` ([`gather_into_thread`]).
const COPIES_SQL: &str = "SELECT COUNT(*), COALESCE(MAX(
                 in_reply_to IS NOT NULL AND ?4 IS NOT NULL AND in_reply_to <> ?4
             ), 0)
             FROM messages WHERE +account = ?1 AND message_id = ?2 AND id <> ?3";

/// Moves the Message-ID's other copies in the account into thread `?5`
/// ([`gather_into_thread`]).
const MOVE_COPIES_SQL: &str = "UPDATE messages SET thread_id = ?5
             WHERE +account = ?1 AND message_id = ?2 AND id <> ?3
               AND thread_id IS NOT ?5
               AND (in_reply_to IS NULL OR ?4 IS NULL OR in_reply_to = ?4)";

/// The rows [`MOVE_COPIES_SQL`] moves, as [`rethreaded_from_sql`] reads them.
const MOVED_COPIES_SQL: &str = "SELECT id, message_id, mailbox, thread_id FROM messages
             WHERE +account = ?1 AND message_id = ?2 AND id <> ?3
               AND thread_id IS NOT ?5
               AND (in_reply_to IS NULL OR ?4 IS NULL OR in_reply_to = ?4)";

/// The thread of the nearest ancestor the headers name and the store holds.
fn thread_from_headers(
    tx: &Connection,
    account: &str,
    in_reply_to: &Option<String>,
    references: &Option<String>,
) -> Result<Option<String>> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(irt) = in_reply_to {
        candidates.extend(split_message_ids(irt));
    }
    if let Some(refs) = references {
        // Nearest ancestor first: the last entry of References is the parent.
        let mut ids = split_message_ids(refs);
        ids.reverse();
        candidates.extend(ids);
    }

    for candidate in candidates {
        let thread: Option<Option<String>> = tx
            .prepare_cached(
                "SELECT thread_id FROM messages WHERE account = ?1 AND message_id = ?2
                 ORDER BY id LIMIT 1",
            )?
            .query_row((account, candidate.as_str()), |row| row.get(0))
            .optional()
            .context("resolving a parent message for threading")?;
        if let Some(Some(thread)) = thread {
            return Ok(Some(thread));
        }
    }
    Ok(None)
}

/// The thread of the oldest row that shares `conversation_id`, leaving out
/// the row `except` (the one being re-threaded).
///
/// The empty string names no conversation, so it matches nothing.
fn thread_from_conversation(
    tx: &Connection,
    account: &str,
    conversation_id: Option<&str>,
    except: Option<i64>,
) -> Result<Option<String>> {
    let Some(conversation) = conversation_id.filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    tx.prepare_cached(
        "SELECT thread_id FROM messages
         WHERE account = ?1 AND conversation_id = ?2 AND thread_id IS NOT NULL
           AND id <> ?3
         ORDER BY id LIMIT 1",
    )?
    .query_row(
        rusqlite::params![account, conversation, except.unwrap_or(0)],
        |row| row.get(0),
    )
    .optional()
    .context("resolving a server conversation for threading")
}

/// Split a `References` / `In-Reply-To` header value into bracketed ids.
pub(crate) fn split_message_ids(value: &str) -> Vec<String> {
    value
        .split('>')
        .filter_map(|part| {
            let start = part.find('<')?;
            Some(format!("{}>", &part[start..]))
        })
        .collect()
}

/// `In-Reply-To` and `References` from the raw bytes.
///
/// Read here rather than carried on [`FetchedEmail`] because only ingest needs
/// them, and parsing the header block alone costs far less than widening a
/// struct every fetch path and test constructs. The header block only: the
/// fetch has already parsed the whole MIME tree once, and these two headers
/// do not depend on it.
fn threading_headers(raw: &[u8]) -> (Option<String>, Option<String>) {
    use mailparse::MailHeaderMap;
    match mailparse::parse_headers(raw) {
        Ok((headers, _)) => (
            headers.get_first_value("In-Reply-To"),
            headers.get_first_value("References"),
        ),
        Err(_) => (None, None),
    }
}

/// The message's `Message-ID`, or a synthesised one. See the module docs for
/// exactly which bytes are hashed.
pub fn resolve_message_id(email: &FetchedEmail, raw: Option<&[u8]>) -> String {
    match email.message_id.as_deref() {
        Some(mid) if !mid.trim().is_empty() => mid.trim().to_string(),
        _ => synthesize_message_id(email, raw),
    }
}

/// `sha256-<hex16>@local.invalid` over the raw bytes, or over the canonical
/// envelope when there are none.
pub fn synthesize_message_id(email: &FetchedEmail, raw: Option<&[u8]>) -> String {
    let mut hasher = Sha256::new();
    match raw {
        Some(raw) => hasher.update(raw),
        None => hasher.update(canonical_envelope(email).as_bytes()),
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in digest.iter().take(8) {
        hex.push_str(&format!("{b:02x}"));
    }
    format!("<sha256-{hex}@local.invalid>")
}

/// The exact bytes hashed when no raw message is available.
fn canonical_envelope(email: &FetchedEmail) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        email.from,
        email.to,
        email.cc.as_deref().unwrap_or(""),
        email.subject,
        email.date,
        email.body_text
    )
}

/// A stable positive uid for a backend that has no UIDs of its own: the first
/// 8 bytes of the SHA-256 of the message's `Message-ID` (the synthesised one
/// when the header is absent), cleared of the sign bit. Graph identifies a
/// message by `internetMessageId` on every endpoint this client uses, so this
/// is as stable an identity as the UID it stands in for.
pub fn graph_uid(message_id: &str) -> i64 {
    let digest = Sha256::digest(message_id.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes) & i64::MAX
}

/// Sortable timestamp for a `Date:` header; `0` when it cannot be parsed, so
/// an undated message sorts to the bottom instead of disappearing.
fn date_sort_for(date: &str) -> i64 {
    chrono::DateTime::parse_from_rfc2822(date)
        .map(|dt| dt.timestamp())
        .unwrap_or(0)
}

/// The newest `date_sort` among the rows the store holds for `account`, or
/// `None` for an account with no rows yet (PERSO-172); before the account's
/// first completed sync, the rows of its Sent mailbox are left out
/// (PERSO-368).
///
/// The floor [`arrived_after`] measures an inserted message against, so a sync
/// that downloads old mail (a Graph backlog drain, a first sync) does not
/// announce it as new. Account-wide rather than per mailbox, because an inbox
/// kept at zero holds no rows and would otherwise silence every arrival into
/// it, and an account whose only held mail is what it sent still has a floor.
///
/// The outbox files its Sent copy whether or not the account has synced: a
/// rebuilt store drains its outbox before its first sync, and that copy,
/// dated when its mail was queued, would make every inbox message of the
/// first sync dated after it look new. Until a pass has recorded a cursor
/// for the account (a `sync_cursors` row, which a rebuild drops with the
/// messages), the Sent rows are therefore no floor, and a store holding only
/// them reads as empty, as a first sync should. A store that cannot answer
/// reads as `None`, the quiet side: a missed notification is the cheaper
/// mistake next to a hundred old messages announced as new.
pub fn newest_held_date(store: &Store, account: &str) -> Option<i64> {
    store
        .conn()
        .query_row(
            "SELECT MAX(date_sort) FROM messages
             WHERE account = ?1
               AND (mailbox <> ?2 OR EXISTS (SELECT 1 FROM sync_cursors WHERE account = ?1))",
            [account, crate::outbox::SENT_ROLE],
            |row| row.get::<_, Option<i64>>(0),
        )
        .unwrap_or_else(|e| {
            warn!("Could not read the newest stored date of '{account}': {e}");
            None
        })
}

/// Whether a message dated `date` (a `Date:` header, RFC 2822) arrived after
/// everything the store held when the pass began, `newest_held` being
/// [`newest_held_date`] read then.
///
/// An empty store has nothing to be newer than, so it answers false: the first
/// sync of an account fills it with mail that is old to its owner. An undated
/// message sorts at `0` and is never newer either.
pub fn arrived_after(newest_held: Option<i64>, date: &str) -> bool {
    newest_held.is_some_and(|floor| date_sort_for(date) > floor)
}

/// List-preview text: the first [`SNIPPET_CHARS`] characters of the body with
/// runs of whitespace collapsed.
fn snippet_for(body: &str) -> String {
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(SNIPPET_CHARS).collect()
}

// ---------------------------------------------------------------------------
// Mailbox and cursor bookkeeping
// ---------------------------------------------------------------------------

/// What a fetch learned about a mailbox from the server, and what the next
/// incremental fetch needs to resume.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailboxCursor {
    pub uidvalidity: Option<i64>,
    /// Highest UID seen by the fetch that recorded this cursor.
    pub last_uid: Option<i64>,
    pub uidnext: Option<i64>,
    pub exists: Option<i64>,
    /// CONDSTORE `HIGHESTMODSEQ` and the UIDs it vouches for (PERSO-202), and
    /// never anything else: the column held a UID until #0054 split it, which
    /// would have made `CHANGEDSINCE` return nothing and no error.
    pub highest_modseq: Option<ModseqMark>,
    /// Graph `deltaLink`: the resume point of `/messages/delta` for this
    /// folder (#0042). Written only by a Graph pass that covered the whole
    /// folder and wrote every message and every read state it found
    /// (PERSO-202), so the token's meaning is "at this point the store held
    /// everything the folder listed"; cleared
    /// by [`clear_mailbox_deltalink`] on expiry, on any doubt about the token
    /// chain, and on a folder-identity change.
    pub deltalink: Option<String>,
    /// The IMAP arrival mark (#0072): the UID above which this mailbox still
    /// owes the store an arrival, so the prune gate stays shut until a pass
    /// reaches through it. `None` means nothing is owed. Always `None` on the
    /// Graph path, whose coverage is by-id rather than positional.
    pub arrival_mark: Option<i64>,
}

/// A CONDSTORE resume point and the part of the mailbox it vouches for
/// (PERSO-202).
///
/// The claim is "every message at or above `from_uid` that the store holds
/// carried the flags the server gave it as of `modseq`", so a later pass may
/// ask `CHANGEDSINCE modseq` about those UIDs and nothing it misses can be a
/// change the store has not seen. Below `from_uid` the mark says nothing, and
/// a pass that reaches there fetches every flag.
///
/// The two numbers are one claim and travel as one value: a modseq recorded
/// with another pass's lower bound would vouch for messages that pass never
/// looked at, which is #0004 (a flag changed elsewhere that never arrives).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModseqMark {
    /// The `HIGHESTMODSEQ` the recording pass's SELECT reported. Always above
    /// 0 and within `i64`, the column's range.
    pub modseq: u64,
    /// The lowest UID the claim covers; 1 is the whole mailbox.
    pub from_uid: u32,
}

impl ModseqMark {
    /// The mark a stored pair of columns describes, or `None` when they make
    /// no claim a delta could rest on.
    ///
    /// A modseq of 0 or below is a column nobody wrote (RFC 7162 sequences
    /// start at 1). A modseq without a lower bound is what every build before
    /// PERSO-202 wrote, and those builds recorded one only off a pass that saw
    /// the whole mailbox, so it covers everything from UID 1. A bound the
    /// column cannot hold as a UID makes the pair unreadable, and an unreadable
    /// claim is no claim.
    fn from_columns(modseq: Option<i64>, from_uid: Option<i64>) -> Option<Self> {
        let modseq = u64::try_from(modseq?).ok().filter(|&m| m > 0)?;
        let from_uid = match from_uid {
            None => 1,
            Some(uid) => u32::try_from(uid).ok()?.max(1),
        };
        Some(Self { modseq, from_uid })
    }
}

/// Record what ingest knows about a mailbox: the `mailboxes` row the read path
/// will list from, and the `sync_cursors` row the next fetch resumes from.
///
/// A UIDVALIDITY change is *not* handled by wiping the mailbox: the messages
/// reappear under new UIDs and ingest rebinds each row through the
/// `message_id` index, which is what keeps thread assignments and blob
/// references across a renumbering.
///
/// # The two carried columns
///
/// `highest_modseq` and `deltalink` are written with `COALESCE(excluded.x, x)`
/// rather than unconditionally, because they are *resume tokens owned by one
/// path*, not observations every pass makes. The CONDSTORE fetch produces a
/// modseq; the full-window fallback and the Graph backend pass `None`. With an
/// unconditional `SET`, the first non-CONDSTORE pass after a CONDSTORE one, and
/// on IMAP that is every quick sync that could not cover the whole mailbox,
/// would wipe the token, the next pass would find NULL, silently fall back to
/// the full window with no error, and #0041's whole delta path would flap
/// between working and not (#0054 review, deferred note 4). The same trap was
/// latent for `deltalink` and #0042.
///
/// `None` therefore means "this pass has nothing to say about the token", and
/// the only way to *clear* one is [`clear_mailbox_modseq`], which the engine
/// calls when a UIDVALIDITY reset makes the stored modseq meaningless. Every
/// other column keeps its unconditional `SET`: they are observations, and an
/// absent one is genuinely absent.
///
/// The modseq's lower bound (`modseq_from_uid`, PERSO-202) is carried with it
/// rather than on its own: it is replaced exactly when the modseq is, so the
/// pair on disk is always one pass's claim ([`ModseqMark`]).
pub fn record_mailbox_cursor(
    store: &Store,
    account: &str,
    mailbox: &str,
    cursor: &MailboxCursor,
) -> Result<()> {
    let conn = store.conn();
    conn.execute(
        "INSERT INTO mailboxes (account, name, uidvalidity, uidnext, exists_count)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (account, name) DO UPDATE SET
            uidvalidity = excluded.uidvalidity,
            uidnext = excluded.uidnext,
            exists_count = excluded.exists_count",
        rusqlite::params![
            account,
            mailbox,
            cursor.uidvalidity,
            cursor.uidnext,
            cursor.exists
        ],
    )
    .context("recording the mailbox row")?;

    // A modseq the column cannot hold is no claim, and is written as none.
    let modseq = cursor.highest_modseq.and_then(|mark| {
        i64::try_from(mark.modseq)
            .ok()
            .map(|m| (m, i64::from(mark.from_uid)))
    });
    conn.execute(
        "INSERT INTO sync_cursors
            (account, mailbox, uidvalidity, last_uid, highest_modseq, modseq_from_uid,
             deltalink, arrival_mark)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (account, mailbox) DO UPDATE SET
            uidvalidity = excluded.uidvalidity,
            last_uid = excluded.last_uid,
            modseq_from_uid = CASE WHEN excluded.highest_modseq IS NULL
                THEN modseq_from_uid ELSE excluded.modseq_from_uid END,
            highest_modseq = COALESCE(excluded.highest_modseq, highest_modseq),
            deltalink = COALESCE(excluded.deltalink, deltalink),
            arrival_mark = excluded.arrival_mark",
        rusqlite::params![
            account,
            mailbox,
            cursor.uidvalidity,
            cursor.last_uid,
            modseq.map(|(m, _)| m),
            modseq.map(|(_, from)| from),
            cursor.deltalink,
            cursor.arrival_mark
        ],
    )
    .context("recording the sync cursor")?;
    Ok(())
}

/// Drop the CONDSTORE resume token for `(account, mailbox)`.
///
/// The counterpart to the `COALESCE` above: a modseq is only meaningful
/// alongside the UIDVALIDITY it was observed under, so a renumbering has to be
/// able to clear it, and `record_mailbox_cursor` deliberately cannot. Called by
/// the sync engine on the same branch that drops the skip list and the ingest
/// failure counts.
///
/// Best-effort: a mailbox with no cursor row updates nothing, and a store error
/// here costs a full-window pass, not correctness.
pub fn clear_mailbox_modseq(store: &Store, account: &str, mailbox: &str) {
    if let Err(e) = store.conn().execute(
        "UPDATE sync_cursors SET highest_modseq = NULL, modseq_from_uid = NULL
         WHERE account = ?1 AND mailbox = ?2",
        (account, mailbox),
    ) {
        log::warn!("could not clear the modseq for {account}/{mailbox}: {e}");
    }
}

/// Take every row in `mailbox` that is parked on one of `uids` off it, parking
/// it on the `-id` sentinel [`crate::store::write::move_row`] already uses for
/// a row that holds no server UID right now (#0117).
///
/// Called on exactly one branch: the tail of a pass that detected a UIDVALIDITY
/// reset, with the UIDs the server listed and the pass did *not* re-ingest. The
/// server has renumbered, so a stored UID is a number the row was given under a
/// numbering that no longer exists, and a row still sitting on one the new
/// numbering hands out is claiming a place nothing has verified. That claim is
/// what makes the defect severe rather than cosmetic: [`known_uids`] is `SELECT
/// uid FROM messages`, so the stale claim puts the recycled UID in the next
/// pass's skip list, the message the server actually holds there is never
/// downloaded, and the server keeps listing the UID so no prune ever clears it
/// either.
///
/// What the caller must leave out of `uids`, and why the set is the caller's to
/// build rather than this function's:
///
/// - a UID the pass ingested. The row on it was written from the message the
///   server holds there, which is the strongest verification there is.
/// - a UID the server does not list. Such a row blocks nothing, and unbinding
///   it would park a row whose message the recreated mailbox no longer holds on
///   a sentinel no prune touches (`vanished_uids` skips `uid <= 0`).
///
/// Freeing a UID is not the same as asking for it. The fetch window is
/// positional (`listed.iter().rev().take(n)` in `list_mailbox_on_session`), so
/// it covers the top of the mailbox, and a row unbound here sits below it by
/// construction: the message that now wears the freed UID arrives on the first
/// pass whose window reaches it, which is a full sync. What the unbinding buys
/// is that such a pass is no longer blocked by the skip list, where before it
/// was blocked like every other pass; the cost is that until then the unbound
/// row carries no server UID, so it is outside the prune and the flag pass, and
/// its body is re-downloaded when its own message comes back.
///
/// Unbinding is not a rebind and does not touch the #0112 gate: no message is
/// moved onto another message's row, the row count is unchanged, and it runs
/// after the pass's own ingest has decided every rebind. What it leaves behind
/// is a row that is rebindable again, which is the degradation a renumbering is
/// entitled to and which #0112 already grants the detecting pass; it just did
/// not survive that pass, because the cursor records the new UIDVALIDITY at the
/// end of it and no later pass reports a reset.
///
/// The UIDs are intersected in Rust rather than pushed into the SQL as an `IN`,
/// for the reason [`rebindable_row`] gives: on a large mailbox this is most of
/// the server's listing, well past what a bound-parameter list may carry.
///
/// Best-effort like [`prune_vanished`]: a row that refuses to update is logged
/// and the rest still go, because the alternative is failing a sync over
/// bookkeeping the next pass would redo anyway.
pub fn unbind_rows_on_uids(store: &Store, account: &str, mailbox: &str, uids: &[i64]) -> usize {
    if uids.is_empty() {
        return 0;
    }
    let listed: std::collections::HashSet<i64> = uids.iter().copied().collect();
    let conn = store.conn();
    let squatters: Vec<i64> = {
        let mut stmt = match conn
            .prepare("SELECT id, uid FROM messages WHERE account = ?1 AND mailbox = ?2 AND uid > 0")
        {
            Ok(stmt) => stmt,
            Err(e) => {
                warn!("Failed to read the rows of '{mailbox}' to unbind: {e:#}");
                return 0;
            }
        };
        let rows = match stmt.query_map((account, mailbox), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        }) {
            Ok(rows) => rows,
            Err(e) => {
                warn!("Failed to read the rows of '{mailbox}' to unbind: {e:#}");
                return 0;
            }
        };
        rows.filter_map(|row| row.ok())
            .filter(|(_, uid)| listed.contains(uid))
            .map(|(id, _)| id)
            .collect()
    };
    if squatters.is_empty() {
        return 0;
    }
    let tx = match conn.unchecked_transaction() {
        Ok(tx) => tx,
        Err(e) => {
            warn!("Failed to open the unbind transaction for '{mailbox}': {e:#}");
            return 0;
        }
    };
    let mut unbound = 0;
    for id in squatters {
        // `-id` is unique per row by construction, so no UPDATE here can
        // collide with another row's UID under `UNIQUE (account, mailbox, uid)`.
        match tx.execute("UPDATE messages SET uid = ?2 WHERE id = ?1", (id, -id)) {
            Ok(n) => unbound += n,
            Err(e) => warn!("Failed to unbind row {id} in '{mailbox}': {e:#}"),
        }
    }
    if let Err(e) = tx.commit() {
        warn!("Failed to commit the unbind for '{mailbox}': {e:#}");
        return 0;
    }
    if unbound > 0 {
        warn!(
            "UIDVALIDITY reset in '{account}/{mailbox}': {unbound} row(s) were parked on a UID \
             the new numbering hands to some other message; they are unbound and follow their \
             own message as it is refetched"
        );
    }
    unbound
}

/// Record a Graph delta resume point and the folder identity it is bound to,
/// and touch nothing else (#0042).
///
/// The narrow twin of [`record_mailbox_cursor`], and it exists because a delta
/// pass makes none of the observations that function writes unconditionally: it
/// never lists the folder, so it does not know `exists`, and going through the
/// wide writer would null the last known-good count on every quick sync. The
/// two columns here are exactly what the pass did learn.
///
/// Best-effort for the same reason as [`clear_mailbox_deltalink`]: a token that
/// failed to persist costs the next pass a full enumeration.
pub fn record_delta_token(store: &Store, account: &str, mailbox: &str, identity: i64, link: &str) {
    if let Err(e) = store.conn().execute(
        "INSERT INTO sync_cursors (account, mailbox, uidvalidity, deltalink)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account, mailbox) DO UPDATE SET
            uidvalidity = excluded.uidvalidity,
            deltalink = excluded.deltalink",
        rusqlite::params![account, mailbox, identity, link],
    ) {
        log::warn!("could not record the deltaLink for {account}/{mailbox}: {e}");
    }
}

/// Drop the Graph delta resume token for `(account, mailbox)`.
///
/// The `deltalink` twin of [`clear_mailbox_modseq`], and it exists for the
/// same reason: `record_mailbox_cursor` carries the token forward with a
/// `COALESCE` and therefore cannot clear it, while the delta path must be able
/// to throw it away the moment it is in doubt (a 410 from Graph, a page chain
/// that ended without a `@odata.deltaLink`, a folder whose id changed under
/// the token). Discarding costs one full enumeration; keeping a token that no
/// longer describes the store would silently skip messages (#0042).
///
/// Best-effort, like its twin: a mailbox with no cursor row updates nothing,
/// and a store error here costs a full-window pass, not correctness.
pub fn clear_mailbox_deltalink(store: &Store, account: &str, mailbox: &str) {
    if let Err(e) = store.conn().execute(
        "UPDATE sync_cursors SET deltalink = NULL WHERE account = ?1 AND mailbox = ?2",
        (account, mailbox),
    ) {
        log::warn!("could not clear the deltaLink for {account}/{mailbox}: {e}");
    }
}

/// The cursor a previous fetch left for `(account, mailbox)`, if any.
pub fn load_mailbox_cursor(
    store: &Store,
    account: &str,
    mailbox: &str,
) -> Result<Option<MailboxCursor>> {
    let cursor = store
        .conn()
        .query_row(
            "SELECT uidvalidity, last_uid, highest_modseq, modseq_from_uid, deltalink,
                    arrival_mark
             FROM sync_cursors
             WHERE account = ?1 AND mailbox = ?2",
            [account, mailbox],
            |row| {
                Ok(MailboxCursor {
                    uidvalidity: row.get(0)?,
                    last_uid: row.get(1)?,
                    uidnext: None,
                    exists: None,
                    highest_modseq: ModseqMark::from_columns(row.get(2)?, row.get(3)?),
                    deltalink: row.get(4)?,
                    arrival_mark: row.get(5)?,
                })
            },
        )
        .optional()
        .context("loading the sync cursor")?;
    Ok(cursor)
}

/// The Message-IDs already ingested for `(account, mailbox)`. The Graph path
/// dedups on this rather than on UIDs, because Graph has none.
pub fn known_message_ids(
    store: &Store,
    account: &str,
    mailbox: &str,
) -> Result<std::collections::HashSet<String>> {
    let mut stmt = store
        .conn()
        .prepare("SELECT message_id FROM messages WHERE account = ?1 AND mailbox = ?2")?;
    let rows = stmt.query_map((account, mailbox), |row| row.get::<_, String>(0))?;
    let mut out = std::collections::HashSet::new();
    for id in rows {
        out.insert(id?);
    }
    Ok(out)
}

/// Apply the server's flags to a row that is already in the store (#TKT-0051).
///
/// `resolve` is handed the flags the row carries now and returns the ones it
/// should carry: which of the three bits a backend is entitled to answer for
/// is the caller's business, not this function's. IMAP fetches the whole
/// `FLAGS` set and replaces it; Graph only knows `isRead` and merges that one
/// bit in, so its passes cannot erase an `\Answered` it was never told about.
///
/// Returns the row when the stored string actually changed, for its
/// `list.patch` `update`, and `None` for a UID the store does not hold or a
/// row that already had these flags. The server is truth here, so there is
/// no cutoff guard: a local flag change becomes a `pending_ops` entry (#0039)
/// rather than a file the sync must not clobber.
///
/// Both statements go through `prepare_cached`: this runs once per UID in the
/// sync window on every pass, so re-preparing them per row would be two fresh
/// SQL compiles per already-held message on the path #0005 and the latency
/// work are about. The update hands the row back with `RETURNING`, so an
/// unchanged row costs nothing more than it did.
pub fn apply_flag(
    store: &Store,
    account: &str,
    mailbox: &str,
    uid: i64,
    resolve: impl FnOnce(MessageFlags) -> MessageFlags,
) -> Result<Option<ChangedRow>> {
    let conn = store.conn();
    let current: Option<Option<String>> = conn
        .prepare_cached(
            "SELECT flags FROM messages WHERE account = ?1 AND mailbox = ?2 AND uid = ?3",
        )
        .context("preparing the flag read")?
        .query_row(rusqlite::params![account, mailbox, uid], |row| row.get(0))
        .optional()
        .context("reading a row's flags")?;
    let Some(current) = current else {
        return Ok(None);
    };
    let flags =
        resolve(MessageFlags::parse(current.as_deref().unwrap_or_default())).to_flag_string();
    conn.prepare_cached(
        "UPDATE messages SET flags = ?4
         WHERE account = ?1 AND mailbox = ?2 AND uid = ?3 AND IFNULL(flags, '') <> ?4
         RETURNING id, message_id",
    )
    .context("preparing the flag update")?
    .query_row(rusqlite::params![account, mailbox, uid, flags], |row| {
        Ok(ChangedRow {
            id: row.get(0)?,
            message_id: row.get(1)?,
        })
    })
    .optional()
    .context("applying server flags")
}

/// A row a sync rewrote in place, as its `list.patch` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedRow {
    /// `messages.id`.
    pub id: i64,
    /// The row's `Message-ID`.
    pub message_id: String,
}

/// What a flag write left on disk: the rows it changed, and whether every
/// update it was handed is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagsApplied {
    /// The rows whose flags this write changed and committed.
    pub changed: Vec<ChangedRow>,
    /// Every update was written and the transaction committed. `false` when a
    /// row refused its update, the transaction would not open, or the commit
    /// failed: some flag the server reported is not in the store.
    pub complete: bool,
}

/// Apply a whole mailbox's worth of server flag sets in one transaction. The
/// IMAP entry point: the server listed every flag it holds, so what it listed
/// is what the row carries.
///
/// Every sync pass hands over the flags of every message the server listed, so
/// this is O(mailbox) `UPDATE`s per pass. In autocommit each one is its own
/// fsync; one transaction makes the pass a single commit.
///
/// Best-effort in the same sense as [`prune_vanished`]: a row that refuses to
/// update is logged and the rest still go, and a commit that fails loses the
/// whole pass's flag updates, logged rather than returned as an error. Neither
/// is recomputed for free: a pass that read its flags as a CONDSTORE delta
/// will not be told about the same change again once a later modseq is
/// recorded, so the caller holding a resume point keeps the old one unless
/// [`FlagsApplied::complete`] says every update landed (PERSO-202).
pub fn apply_flags(
    store: &Store,
    account: &str,
    mailbox: &str,
    flags: impl IntoIterator<Item = (i64, MessageFlags)>,
) -> FlagsApplied {
    apply_flag_updates(
        store,
        account,
        mailbox,
        flags
            .into_iter()
            .map(|(uid, server)| (uid, move |_| server)),
    )
}

/// Apply a whole mailbox's worth of server `\Seen` states in one transaction,
/// leaving the history bits (#TKT-0051) alone. The Graph entry point: Graph
/// answers `isRead` and nothing else, so a pass that wrote the whole flag set
/// would erase every `\Answered` and `$Forwarded` the store holds.
pub fn apply_seen_flags(
    store: &Store,
    account: &str,
    mailbox: &str,
    flags: impl IntoIterator<Item = (i64, bool)>,
) -> FlagsApplied {
    apply_flag_updates(
        store,
        account,
        mailbox,
        flags
            .into_iter()
            .map(|(uid, seen)| (uid, move |have: MessageFlags| have.with_seen(seen))),
    )
}

/// Apply a whole mailbox's worth of Graph flag states in one transaction: the
/// Graph entry point (PERSO-171).
///
/// The server's `\Seen` replaces the row's, as in [`apply_seen_flags`]. Its
/// answered and forwarded bits, read off Outlook's `PidTagLastVerbExecuted`,
/// are only ever added: the property holds the *last* verb alone, so a
/// forward after a reply reads as a forward, and a delta entry carries no
/// verb at all. Neither says the message was never answered, so neither may
/// clear a bit the row holds. The star is left alone, as Graph does not
/// mirror it (#0007).
pub fn apply_graph_flags(
    store: &Store,
    account: &str,
    mailbox: &str,
    flags: impl IntoIterator<Item = (i64, MessageFlags)>,
) -> FlagsApplied {
    apply_flag_updates(
        store,
        account,
        mailbox,
        flags.into_iter().map(|(uid, server)| {
            (uid, move |have: MessageFlags| MessageFlags {
                answered: have.answered || server.answered,
                forwarded: have.forwarded || server.forwarded,
                ..have.with_seen(server.seen)
            })
        }),
    )
}

/// The shared transaction the entry points above run in.
fn apply_flag_updates<F>(
    store: &Store,
    account: &str,
    mailbox: &str,
    updates: impl IntoIterator<Item = (i64, F)>,
) -> FlagsApplied
where
    F: FnOnce(MessageFlags) -> MessageFlags,
{
    let failed = FlagsApplied {
        changed: Vec::new(),
        complete: false,
    };
    let tx = match store.conn().unchecked_transaction() {
        Ok(tx) => tx,
        Err(e) => {
            warn!("Failed to open the flag transaction for '{mailbox}': {e:#}");
            return failed;
        }
    };
    let mut applied = FlagsApplied {
        changed: Vec::new(),
        complete: true,
    };
    for (uid, resolve) in updates {
        match apply_flag(store, account, mailbox, uid, resolve) {
            Ok(Some(row)) => applied.changed.push(row),
            Ok(None) => {}
            Err(e) => {
                warn!("Failed to apply the flags of UID {uid}: {e:#}");
                applied.complete = false;
            }
        }
    }
    if let Err(e) = tx.commit() {
        warn!("Failed to commit the flags for '{mailbox}': {e:#}");
        return failed;
    }
    applied
}

/// Record on each Graph row of `mailbox` the Graph id its folder listed it
/// under, `(Message-ID, Graph id)` per listed item, in one transaction; the
/// number of rows whose id changed (PERSO-245).
///
/// The id is what a move, delete or read toggle of the row acts on
/// ([`crate::ops::GraphCopy`]). Graph's default id changes when the item
/// moves, so it is written again by every listing rather than once at ingest:
/// a row a local move took to this folder (on its `-id` sentinel, with no id)
/// gains the moved item's new one, and a row whose item another client moved
/// out and back has its stale one replaced. Matched on the `Message-ID` rather
/// than on [`graph_uid`] for the first of those reasons. A row this pass
/// cannot bind keeps the id it had, and an op on it falls back on the folder's
/// one copy.
pub fn bind_graph_ids<'a>(
    store: &Store,
    account: &str,
    mailbox: &str,
    listed: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> usize {
    let bind = || -> Result<usize> {
        let tx = store
            .conn()
            .unchecked_transaction()
            .context("opening the Graph id transaction")?;
        let mut bound = 0;
        {
            let mut stmt = tx.prepare(
                "UPDATE messages SET graph_id = ?4
                 WHERE account = ?1 AND mailbox = ?2 AND message_id = ?3
                   AND graph_id IS NOT ?4",
            )?;
            for (message_id, graph_id) in listed {
                bound += stmt.execute(rusqlite::params![account, mailbox, message_id, graph_id])?;
            }
        }
        tx.commit().context("committing the Graph ids")?;
        Ok(bound)
    };
    bind().unwrap_or_else(|e| {
        warn!("Failed to record the Graph ids of '{mailbox}': {e:#}");
        0
    })
}

/// How close to now a row's own `Date:` may be before the prune leaves it
/// alone: 15 minutes, the watcher's longest poll delay
/// ([`crate::outbox::backoff_secs`]'s ceiling), so a row survives at least one
/// full poll cycle at the worst backoff before anything can delete it.
pub const PRUNE_MIN_AGE_SECS: i64 = 900;

/// Whether a row dated `date_sort` is too fresh for a prune to touch, given the
/// current time.
///
/// The window is symmetric because the input is the message's own `Date:`
/// header, not an ingest timestamp: a sender's clock running fast puts a
/// just-arrived message slightly in the future, and that message needs the same
/// protection. Symmetry also keeps the guard from being permanent -- a header
/// dated 2099 is far outside the window in the other direction, so it is
/// prunable rather than immortal. An unparseable date stores `0`, which is
/// prunable, matching the rest of the code's treatment of it as "oldest".
fn too_fresh_to_prune(date_sort: i64, now: i64) -> bool {
    (now - date_sort).abs() < PRUNE_MIN_AGE_SECS
}

/// Whether a pass may apply the prunes it collected, given `(enumeration was
/// complete, download was incomplete)` for every target it synced.
///
/// One partial target suspends the prune for *all* of them, which is the whole
/// point: the reason an inbox row may be deleted is that some other target
/// ingested the copy the message moved to, so a target that did not finish
/// invalidates every other target's diff as well. A full sync
/// (`limit = usize::MAX`) never truncates, so the deferred prunes are applied
/// by the next uncapped pass; nothing is lost, only postponed (#0065).
///
/// Both backends gate on this. What the two flags *mean* is backend-specific:
/// Graph pages a folder and counts every message it found but could not fetch
/// ([`crate::graph::sync_mailboxes`]), while IMAP enumerates the whole
/// mailbox in one `UID SEARCH ALL` and counts only the arrivals above its
/// high-water mark, because its window is positional and the backlog under it
/// is skipped by design (#0072).
pub fn pass_may_prune(coverage: &[(bool, bool)]) -> bool {
    coverage
        .iter()
        .all(|&(complete, truncated)| complete && !truncated)
}

/// How many passes may download a message and fail to write it before the pass
/// stops holding the prune gate shut for it (#0074).
///
/// Three, because the failures worth retrying are transient (a locked store, a
/// blob write that lost a race) and clear on the next pass, while the ones that
/// do not clear -- a MIME the parser rejects, a body the store will not take --
/// are deterministic and will fail identically for as long as the server keeps
/// listing the message. Retrying forever is the deadlock #0072 closed from the
/// other side: one unwritable message would suspend the prune for the whole
/// account until someone noticed.
///
/// A body the IMAP server refuses to send when asked for alone counts the
/// same way (PERSO-333): a refusal that lasts is as deterministic as a MIME
/// the parser rejects, and one that passes clears on the next pass.
pub const MAX_INGEST_ATTEMPTS: i64 = 3;

/// How long after the last failure that counted the next one counts again
/// towards [`MAX_INGEST_ATTEMPTS`] (PERSO-333 review).
///
/// [`MAX_INGEST_ATTEMPTS`] counts passes, and passes come in bursts: the IDLE
/// watcher runs one per arrival, so three can fall within a minute. Without a
/// spacing, one passing refusal (Gmail's transient `NO`) or a store locked for
/// a few seconds would use the whole budget up in that minute and leave the
/// message to its daily retry, and an outage that refuses even single fetches
/// would do it to every message that arrived in its window. With a spacing of
/// half an hour, the third counted failure is at least an hour after the
/// first. An hour is past any per-request hiccup and the usual length of a
/// provider's partial-failure incident, and costs only that hour of deferred
/// prunes, which run on the pass after the give-up; nothing is lost while the
/// message is still retried.
pub const FAILURE_SPACING_SECS: i64 = 1_800;

/// How long an IMAP pass leaves a message it has given up on alone before it
/// asks for it again (PERSO-333).
///
/// A message given up on is no longer owed, so downloading it on every pass
/// buys nothing a daily retry does not: a body the server refuses to send
/// (Gmail's `NO Some messages could not be FETCHed`) can be a transient
/// refusal, and a message the store rejects can be one a later build accepts,
/// and either comes in within a day. A retry that fails again refreshes the
/// count's `updated`, so the message waits another day; one that succeeds
/// clears the count. A UIDVALIDITY reset clears it too
/// ([`clear_mailbox_ingest_failures`]), which makes every renumbered message
/// owed again at once, and a full sync, which only a user asks for from the
/// TUI or the desktop app, asks for every message given up on at once too,
/// except in a `status-only` folder, whose window caps a full sync as well.
pub const GIVEN_UP_RETRY_SECS: i64 = 86_400;

/// Count one failed attempt to write `uid`, and answer whether the message is
/// still owed, i.e. whether it must keep the arrival mark below itself.
///
/// `false` is the give-up answer: the message has failed
/// [`MAX_INGEST_ATTEMPTS`] times, so it stops counting against coverage and the
/// gate may open over it. The row stays, so the give-up is visible in the file
/// and a later success still clears it.
///
/// A failure counts only once [`FAILURE_SPACING_SECS`] has passed since the
/// last one that did, `updated`; one sooner keeps the message owed and changes
/// nothing but `last_error`. The spacing holds for both kinds of failure: a
/// store that will not write is as likely to be locked for a few seconds as a
/// server's refusal is to pass, and now that a give-up leaves the message
/// alone for [`GIVEN_UP_RETRY_SECS`], a burst of passes must not reach it.
///
/// A store that cannot even record the failure answers `true`, the conservative
/// side: an unrecorded attempt can never reach the bound, so the worst case is
/// the pre-#0074 behaviour of retrying, never a gate opened over a hole.
pub fn record_ingest_failure(
    store: &Store,
    account: &str,
    mailbox: &str,
    uid: i64,
    error: &str,
) -> bool {
    let conn = store.conn();
    let now = crate::outbox::unix_now();
    let attempts: rusqlite::Result<i64> = conn.query_row(
        "INSERT INTO ingest_failures (account, mailbox, uid, attempts, last_error, updated)
         VALUES (?1, ?2, ?3, 1, ?4, ?5)
         ON CONFLICT (account, mailbox, uid) DO UPDATE SET
            attempts = CASE
                WHEN ingest_failures.updated IS NULL OR ingest_failures.updated <= ?5 - ?6
                THEN ingest_failures.attempts + 1 ELSE ingest_failures.attempts END,
            last_error = excluded.last_error,
            updated = CASE
                WHEN ingest_failures.updated IS NULL OR ingest_failures.updated <= ?5 - ?6
                THEN excluded.updated ELSE ingest_failures.updated END
         RETURNING attempts",
        rusqlite::params![account, mailbox, uid, error, now, FAILURE_SPACING_SECS],
        |row| row.get(0),
    );
    match attempts {
        Ok(attempts) => attempts < MAX_INGEST_ATTEMPTS,
        Err(e) => {
            warn!("Failed to record the ingest failure of UID {uid} in '{mailbox}': {e}");
            true
        }
    }
}

/// Record one failed ingest and answer whether it still counts against this
/// pass, i.e. whether the pass must keep reporting itself short for it (#0074).
///
/// `false` is the give-up answer and the only escape from the deadlock the
/// failure would otherwise be for a message the store rejects
/// deterministically. It is loud, because it is the one place where the client
/// knowingly leaves a message the server lists out of the store.
///
/// `location` names the mailbox as the user knows it (the IMAP server name, the
/// Graph folder), and is only ever used in that warning.
pub fn note_ingest_failure(
    store: &Store,
    account: &str,
    mailbox: &str,
    location: &str,
    uid: i64,
    error: &str,
) -> bool {
    if record_ingest_failure(store, account, mailbox, uid, error) {
        return true;
    }
    warn!(
        "Giving up on UID {uid} in '{location}' after {MAX_INGEST_ATTEMPTS} failed ingest \
         attempts ({error}): it no longer holds the prune back. The message stays on the server \
         and out of the store."
    );
    false
}

/// What `ingest_failures.last_error` starts with for a body the server refused
/// to send, the server's words after it: what tells a refusal from a message
/// the store would not write in the sync status (PERSO-334).
const REFUSED_PREFIX: &str = "the server refused to send it: ";

/// Every message of `account` the sync has given up on for now and holds no
/// row for, by mailbox and UID: the list the sync status shows (PERSO-334).
///
/// An IMAP UID's retry is [`GIVEN_UP_RETRY_SECS`] after its last attempt; a
/// UID no IMAP server issues is a Graph message's hash, which is not shown
/// and has no retry time: only a full sync asks for it again. A store that cannot answer lists nothing, and says
/// so in the log: the status is a report, and the next tick reads it again.
pub fn given_up_report(
    store: &Store,
    account: &str,
    now: i64,
) -> Vec<mp_protocol::events::GivenUpMessage> {
    use mp_protocol::events::{GivenUpKind, GivenUpMessage};
    /// `(mailbox, uid, last_error, updated)` of one `ingest_failures` row.
    type Row = (String, i64, Option<String>, Option<i64>);
    let read = || -> rusqlite::Result<Vec<Row>> {
        let mut stmt = store.conn().prepare(
            "SELECT f.mailbox, f.uid, f.last_error, f.updated FROM ingest_failures f
             WHERE f.account = ?1 AND f.attempts >= ?2
               AND NOT EXISTS (SELECT 1 FROM messages m
                               WHERE m.account = f.account AND m.mailbox = f.mailbox
                                 AND m.uid = f.uid)
             ORDER BY f.mailbox, f.uid",
        )?;
        let rows = stmt.query_map(rusqlite::params![account, MAX_INGEST_ATTEMPTS], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect()
    };
    let rows = read().unwrap_or_else(|e| {
        warn!("Failed to read the messages given up on of '{account}': {e}");
        Vec::new()
    });
    rows.into_iter()
        .map(|(mailbox, uid, error, updated)| {
            let error = error.unwrap_or_default();
            let (kind, reason) = match error.strip_prefix(REFUSED_PREFIX) {
                Some(words) => (GivenUpKind::Refused, words.to_string()),
                None => (GivenUpKind::Unwritable, error.clone()),
            };
            let imap_uid = u32::try_from(uid).ok();
            let retry_at = imap_uid.map(|_| {
                let at = updated.unwrap_or(now) + GIVEN_UP_RETRY_SECS;
                chrono::DateTime::from_timestamp(at, 0)
                    .map(|utc| utc.with_timezone(&chrono::Local).to_rfc3339())
                    .unwrap_or_default()
            });
            GivenUpMessage {
                mailbox,
                uid: imap_uid,
                kind,
                reason,
                retry_at,
            }
        })
        .collect()
}

/// Record that the server refused to send `uid` when asked for it alone, and
/// answer whether it is still owed, as [`note_ingest_failure`] answers for a
/// message the store would not write (PERSO-333): the same counter, spacing
/// and bound. The give-up says so in the server's words and names when mp
/// asks again ([`refusal_give_up_words`]); `full_sync_asks` is whether a full
/// sync of the mailbox asks at once, which a `status-only` folder's window
/// keeps it from doing.
pub fn note_fetch_refusal(
    store: &Store,
    account: &str,
    mailbox: &str,
    location: &str,
    uid: i64,
    words: &str,
    full_sync_asks: bool,
) -> bool {
    let error = format!("{REFUSED_PREFIX}{words}");
    if record_ingest_failure(store, account, mailbox, uid, &error) {
        return true;
    }
    let retry_at = crate::outbox::unix_now() + GIVEN_UP_RETRY_SECS;
    warn!(
        "{}",
        refusal_give_up_words(
            uid,
            location,
            words,
            &local_minute(retry_at),
            full_sync_asks
        )
    );
    false
}

/// The warning a refusal given up on logs, `retry_at` the local time mp asks
/// again. A full sync is the TUI's or the desktop app's (`sync.full`): `mp
/// sync` is a quick pass, whatever its `-n`.
pub fn refusal_give_up_words(
    uid: i64,
    location: &str,
    words: &str,
    retry_at: &str,
    full_sync_asks: bool,
) -> String {
    let minutes = (MAX_INGEST_ATTEMPTS - 1) * FAILURE_SPACING_SECS / 60;
    let at_once = if full_sync_asks {
        ", or at once on a full sync from the TUI or the desktop app"
    } else {
        ""
    };
    format!(
        "Giving up for now on UID {uid} in '{location}': the server refused to send it on \
         {MAX_INGEST_ATTEMPTS} passes over at least {minutes} minutes ({words}). It no longer \
         holds the prune back; mp asks the server for it again after {retry_at}{at_once}."
    )
}

/// `at`, a Unix time, as the local minute a log line names.
pub fn local_minute(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| at.to_string())
}

/// Note, at the first pass that fails to bring `uid` in, whether the message
/// was new mail by that pass's rule ([`crate::sync::NewMail`]), in
/// `ingest_failures.was_arrival` (PERSO-335). `None` is a message the rule
/// could not judge and is stored as no answer.
///
/// The pass that finally writes the message cannot ask the rule again: the
/// failed pass recorded its top above the message, or wrote newer mail beside
/// it, so by then the message reads as old and was announced by nobody.
/// [`clear_ingest_failure`] hands this answer to that pass instead.
///
/// Called before the failure is counted, on every failure, and writes only
/// when the message has no row yet: the first answer stands however often the
/// message fails again, and a row a build before the column wrote keeps its
/// `NULL`, since nobody knows what the message was when it first failed. The
/// row it makes holds no attempt until [`record_ingest_failure`] counts this
/// one. A store that cannot write it leaves no answer, the quiet side.
pub fn remember_failed_arrival(
    store: &Store,
    account: &str,
    mailbox: &str,
    uid: i64,
    was_arrival: Option<bool>,
) {
    if let Err(e) = store.conn().execute(
        "INSERT INTO ingest_failures (account, mailbox, uid, was_arrival)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account, mailbox, uid) DO NOTHING",
        rusqlite::params![account, mailbox, uid, was_arrival],
    ) {
        warn!("Failed to note whether UID {uid} in '{mailbox}' was new mail: {e}");
    }
}

/// Forget the failure history of `uid`, because a pass has now written it,
/// and answer whether the message was new mail at the pass that first failed
/// to ([`remember_failed_arrival`]): the pass that wrote it announces it then
/// (PERSO-335). `false` for a message that never failed, one that was backlog,
/// and a row with no answer.
///
/// The answer goes with the row, in one statement, so it is given once: the
/// pass that takes it holds the only copy, in the new mail it reports, as it
/// holds every other arrival it announces.
///
/// Called on every successful ingest rather than only after a known failure:
/// the row is keyed by UID, and a rebind can hand the same UID to a different
/// message, which must not inherit anyone's attempts. The other half of that
/// guarantee is [`clear_mailbox_ingest_failures`], because a UIDVALIDITY reset
/// renumbers every UID at once and a success is not enough there: a UID nobody
/// re-lists, or one whose new message *also* fails, would otherwise keep a
/// stale count.
pub fn clear_ingest_failure(store: &Store, account: &str, mailbox: &str, uid: i64) -> bool {
    // Cached: the sync runs it after every message it writes.
    let cleared = store
        .conn()
        .prepare_cached(
            "DELETE FROM ingest_failures WHERE account = ?1 AND mailbox = ?2 AND uid = ?3
             RETURNING was_arrival",
        )
        .and_then(|mut stmt| {
            stmt.query_row(rusqlite::params![account, mailbox, uid], |row| {
                row.get::<_, Option<bool>>(0)
            })
        })
        .optional();
    match cleared {
        Ok(was_arrival) => was_arrival.flatten().unwrap_or(false),
        Err(e) => {
            warn!("Failed to clear the ingest failure of UID {uid} in '{mailbox}': {e}");
            false
        }
    }
}

/// Forget every failure this mailbox has recorded, because the UIDs they are
/// keyed by no longer name the same messages (#0074 review).
///
/// Called at a detected UIDVALIDITY reset: the server has renumbered the
/// mailbox, so a surviving row would charge its attempts to whatever message
/// lands on that number next -- possibly giving up on a freshly-fetched message
/// on its first real failure. Dropping the counters costs at most three more
/// retries of a message that will fail anyway.
pub fn clear_mailbox_ingest_failures(store: &Store, account: &str, mailbox: &str) {
    if let Err(e) = store.conn().execute(
        "DELETE FROM ingest_failures WHERE account = ?1 AND mailbox = ?2",
        rusqlite::params![account, mailbox],
    ) {
        warn!("Failed to clear the ingest failures of '{mailbox}': {e}");
    }
}

/// The UIDs of `mailbox` given up on less than [`GIVEN_UP_RETRY_SECS`] before
/// `now`, each with the time its retry is due: what an IMAP pass leaves out of
/// its body download and counts as covered (PERSO-333). A store that cannot
/// answer leaves none out, the conservative side: the message is asked for and
/// counted again.
pub fn given_up_uids(
    store: &Store,
    account: &str,
    mailbox: &str,
    now: i64,
) -> std::collections::BTreeMap<i64, i64> {
    let read = || -> rusqlite::Result<std::collections::BTreeMap<i64, i64>> {
        let mut stmt = store.conn().prepare(
            "SELECT uid, updated + ?5 FROM ingest_failures
             WHERE account = ?1 AND mailbox = ?2 AND attempts >= ?3 AND updated > ?4",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![
                account,
                mailbox,
                MAX_INGEST_ATTEMPTS,
                now - GIVEN_UP_RETRY_SECS,
                GIVEN_UP_RETRY_SECS
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        rows.collect()
    };
    read().unwrap_or_else(|e| {
        warn!("Failed to read the messages given up on in '{mailbox}': {e}");
        std::collections::BTreeMap::new()
    })
}

/// Ingest `input` as one more copy beside every row its mailbox already
/// holds, as a sync whose listing carries all their UIDs does: the way a test
/// puts two copies of one Message-ID in one mailbox (PERSO-239), which a
/// plain [`ingest_message`] would rebind onto the first row instead. Answers
/// the new row's id.
#[cfg(test)]
pub(crate) fn ingest_twin(store: &Store, blobs: &BlobStore, input: &IngestInput) -> i64 {
    let listed: std::collections::HashSet<i64> = store
        .conn()
        .prepare("SELECT uid FROM messages WHERE account = ?1 AND mailbox = ?2")
        .and_then(|mut statement| {
            statement
                .query_map((input.account, input.mailbox), |row| row.get(0))?
                .collect()
        })
        .expect("the mailbox's UIDs");
    let outcome = ingest_message_threaded(
        store,
        blobs,
        input,
        &RebindPolicy::UnlessListed(&listed),
        None,
    )
    .expect("ingest the second copy");
    assert!(outcome.inserted, "a second copy is a row of its own");
    outcome.row_id
}

/// Move every recorded failure back by [`FAILURE_SPACING_SECS`], as the time
/// between two passes an hour apart would: what lets a test count its next
/// failure (PERSO-333 review).
#[cfg(test)]
pub(crate) fn space_ingest_failures(store: &Store) {
    store
        .conn()
        .execute(
            "UPDATE ingest_failures SET updated = updated - ?1",
            [FAILURE_SPACING_SECS],
        )
        .expect("age the recorded failures");
}

/// The UIDs of `mailbox` the sync has given up on and holds no row for,
/// whenever their retry is due: the arrivals the arrival mark no longer waits
/// for, which a consumer that walks the mailbox by UID behind that mark (the
/// mail hooks) has to pick up once they are written late (PERSO-333). A store
/// that cannot answer is an error, never an empty set: the caller forgets an
/// owed UID that is no longer in it.
pub fn given_up_unwritten(
    store: &Store,
    account: &str,
    mailbox: &str,
) -> Result<std::collections::HashSet<i64>> {
    let read = || -> rusqlite::Result<std::collections::HashSet<i64>> {
        let mut stmt = store.conn().prepare(
            "SELECT f.uid FROM ingest_failures f
             WHERE f.account = ?1 AND f.mailbox = ?2 AND f.attempts >= ?3
               AND NOT EXISTS (SELECT 1 FROM messages m
                               WHERE m.account = f.account AND m.mailbox = f.mailbox
                                 AND m.uid = f.uid)",
        )?;
        let rows = stmt.query_map(
            rusqlite::params![account, mailbox, MAX_INGEST_ATTEMPTS],
            |row| row.get::<_, i64>(0),
        )?;
        rows.collect()
    };
    read().with_context(|| format!("reading the messages given up on in '{mailbox}'"))
}

/// Forget the failure rows of `mailbox` whose UID is not in `listed`
/// (PERSO-334 review): a message the server no longer lists, deleted or moved
/// elsewhere, is owed nothing, and a row left behind would keep the sync
/// status saying it is still on the server and asked for again. `listed` is
/// a whole, trusted listing of the mailbox, which only the caller can vouch
/// for. Answers how many rows went.
pub fn forget_unlisted_failures(
    store: &Store,
    account: &str,
    mailbox: &str,
    listed: &std::collections::HashSet<i64>,
) -> usize {
    let forget = || -> rusqlite::Result<usize> {
        let held: Vec<i64> = store
            .conn()
            .prepare("SELECT uid FROM ingest_failures WHERE account = ?1 AND mailbox = ?2")?
            .query_map(rusqlite::params![account, mailbox], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut gone = 0;
        for uid in held.into_iter().filter(|uid| !listed.contains(uid)) {
            gone += store.conn().execute(
                "DELETE FROM ingest_failures WHERE account = ?1 AND mailbox = ?2 AND uid = ?3",
                rusqlite::params![account, mailbox, uid],
            )?;
        }
        Ok(gone)
    };
    forget().unwrap_or_else(|e| {
        warn!("Failed to forget the unlisted failures of '{mailbox}': {e}");
        0
    })
}

/// Forget the failure rows of every mailbox of `account` but `kept`, the
/// mailboxes the account syncs (PERSO-334 review): a folder deleted on the
/// server or no longer synced is never listed again, so nothing else would
/// ever drop its rows. Answers how many rows went.
pub fn forget_failures_outside(store: &Store, account: &str, kept: &[String]) -> usize {
    let forget = || -> rusqlite::Result<usize> {
        let held: Vec<String> = store
            .conn()
            .prepare("SELECT DISTINCT mailbox FROM ingest_failures WHERE account = ?1")?
            .query_map([account], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut gone = 0;
        for mailbox in held.iter().filter(|mailbox| !kept.contains(mailbox)) {
            gone += store.conn().execute(
                "DELETE FROM ingest_failures WHERE account = ?1 AND mailbox = ?2",
                rusqlite::params![account, mailbox],
            )?;
        }
        Ok(gone)
    };
    forget().unwrap_or_else(|e| {
        warn!("Failed to forget the failures of the folders '{account}' lost: {e}");
        0
    })
}

/// How many passes have failed to write `uid`. `0` when nothing is recorded.
pub fn ingest_failure_attempts(store: &Store, account: &str, mailbox: &str, uid: i64) -> i64 {
    store
        .conn()
        .query_row(
            "SELECT attempts FROM ingest_failures
             WHERE account = ?1 AND mailbox = ?2 AND uid = ?3",
            rusqlite::params![account, mailbox, uid],
            |row| row.get(0),
        )
        .unwrap_or(0)
}

/// How many messages one Graph pass repairs per mailbox at most.
///
/// Each costs one or two requests and a download of every attachment it
/// carries, so the bound keeps a tick cheap however large the backlog; a
/// backlog drains over the following passes, newest first.
pub const ATTACHMENT_REPAIRS_PER_PASS: usize = 10;

/// The first wait after a failed attachment repair, doubled per further
/// failure up to [`ATTACHMENT_REPAIR_MAX_BACKOFF_SECS`].
pub const ATTACHMENT_REPAIR_BASE_BACKOFF_SECS: i64 = 3600;

/// The longest wait between two repair attempts of one message: a message
/// whose fetch keeps failing costs one request a day, and is never given up
/// on, because the failure that left it without attachments may well be a bug
/// a later build fixes (the 400 every Graph attachment fetch returned until
/// the attachment list stopped narrowing with `$select`).
pub const ATTACHMENT_REPAIR_MAX_BACKOFF_SECS: i64 = 86_400;

/// A message the Graph attachment repair should look at: the server said it
/// has attachments, the store holds none for it, and the repair has neither
/// settled it nor is waiting out a backoff on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRepairCandidate {
    pub row_id: i64,
    pub uid: i64,
    pub message_id: String,
}

/// The messages of `(account, mailbox)` that are owed their attachments,
/// newest first, at most `limit` of them.
///
/// `has_attachments` is Graph's `hasAttachments` as the first ingest recorded
/// it, and an `attachment` blob reference is what that ingest wrote when the
/// fetch worked, so the gap between the two is exactly the messages whose
/// attachment fetch failed. A row parked on a negative UID is skipped: it is
/// waiting for its own message to come back and is rewritten when it does.
///
/// A row [`mark_inline_only_rows`] found owed its inline images is a candidate
/// too, whatever its `has_attachments`: its repair row is due (`retry_at` not
/// `NULL`) and it holds no attachment reference.
pub fn attachment_repair_candidates(
    store: &Store,
    account: &str,
    mailbox: &str,
    now: i64,
    limit: usize,
) -> Result<Vec<AttachmentRepairCandidate>> {
    let mut stmt = store.conn().prepare(
        "SELECT m.id, m.uid, m.message_id FROM messages m
         WHERE m.account = ?1 AND m.mailbox = ?2 AND m.uid > 0
           AND (m.has_attachments = 1
                OR EXISTS (SELECT 1 FROM attachment_repairs r
                           WHERE r.message_row = m.id AND r.retry_at IS NOT NULL))
           AND NOT EXISTS (SELECT 1 FROM message_blobs b
                           WHERE b.message_row = m.id AND b.kind = 'attachment')
           AND NOT EXISTS (SELECT 1 FROM attachment_repairs r
                           WHERE r.message_row = m.id
                             AND (r.retry_at IS NULL OR r.retry_at > ?3))
         ORDER BY m.date_sort DESC, m.id DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![account, mailbox, now, limit as i64],
        |row| {
            Ok(AttachmentRepairCandidate {
                row_id: row.get(0)?,
                uid: row.get(1)?,
                message_id: row.get(2)?,
            })
        },
    )?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("reading the attachment repair candidates")
}

/// Give `row_id` the attachments a first ingest could not fetch, returning how
/// many references were written.
///
/// Only the attachment references are added: the row's envelope, flags, body
/// and thread stay as they are, so a local flag change the server has not seen
/// yet is not overwritten by a repair. A row that already holds an attachment
/// reference (a concurrent re-ingest got there first) is left alone and
/// answers `0`. Writes the blob files first and the references in one
/// transaction, acquiring each blob, the same order [`ingest_message`] keeps.
/// A successful repair also drops the row's repair state, and records the row
/// as updated for the daemon's `list.patch` once it committed.
pub fn attach_missing_attachments(
    store: &Store,
    blobs: &BlobStore,
    row_id: i64,
    calendar_ics: Option<&[u8]>,
    attachments: &[crate::parse::AttachmentData],
) -> Result<usize> {
    let html = crate::store::read::load_html(store, blobs, row_id);
    let refs = attachment_refs(blobs, html.as_deref(), calendar_ics, attachments)?;
    if refs.is_empty() {
        return Ok(0);
    }
    // Begun before the commit, as every listed write is (D3g), though an
    // update shifts no window: the rule then needs no case of its own.
    let pending = crate::sync::listeners::begin(store.path());
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the attachment repair transaction")?;
    let already: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM message_blobs
                            WHERE message_row = ?1 AND kind = 'attachment')",
            [row_id],
            |row| row.get(0),
        )
        .context("checking the row's attachment references")?;
    if already {
        return Ok(0);
    }
    for r in &refs {
        blobs.acquire(&tx, &r.hash, r.size)?;
        insert_blob_ref(&tx, row_id, r).context("recording a repaired attachment reference")?;
    }
    let added: i64 = refs.iter().map(|r| r.size as i64).sum();
    tx.execute(
        "UPDATE messages SET has_attachments = ?3, size = IFNULL(size, 0) + ?2 WHERE id = ?1",
        rusqlite::params![
            row_id,
            added,
            has_real_attachments(true, None, &refs) as i64
        ],
    )
    .context("updating the repaired row")?;
    tx.execute(
        "DELETE FROM attachment_repairs WHERE message_row = ?1",
        [row_id],
    )
    .context("clearing the repair state")?;
    let listed = listed_row(&tx, row_id)?;
    tx.commit()
        .context("committing the attachment repair transaction")?;
    if let Some(listed) = listed {
        record_updated(pending, row_id, listed);
    }
    Ok(refs.len())
}

/// The `(message_id, mailbox)` of `row_id`, which a listed update names;
/// `None` once the row is gone.
fn listed_row(tx: &Transaction<'_>, row_id: i64) -> Result<Option<(String, String)>> {
    tx.query_row(
        "SELECT message_id, mailbox FROM messages WHERE id = ?1",
        [row_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .context("reading the repaired row's key")
}

/// Record the committed in-place change of one listed row for the daemon's
/// `list.patch` on `pending`, begun before the commit, as a sync pass records
/// its own repairs (D3i): the Graph attachment repair and inline backfill run
/// outside the pass's sink.
fn record_updated(
    pending: crate::sync::listeners::Pending,
    row_id: i64,
    (message_id, mailbox): (String, String),
) {
    pending.record(crate::sync::ListedChanges {
        rows: vec![crate::sync::Listed {
            id: row_id,
            message_id,
            mailbox,
            change: crate::sync::ListedChange::Updated,
            thread: None,
        }],
        resets: Vec::new(),
        marked: Vec::new(),
    });
}

/// Record that the server answered for `row_id` and has no attachment content
/// to give (only attached Outlook items or cloud links), so the repair never
/// asks again.
pub fn settle_attachment_repair(store: &Store, row_id: i64) -> Result<()> {
    store
        .conn()
        .execute(
            "INSERT INTO attachment_repairs (message_row, attempts, retry_at, last_error)
             VALUES (?1, 0, NULL, NULL)
             ON CONFLICT (message_row) DO UPDATE SET retry_at = NULL, last_error = NULL",
            [row_id],
        )
        .context("settling the attachment repair")?;
    Ok(())
}

/// The wait after the `attempts`-th failed repair of one message.
pub fn attachment_repair_backoff_secs(attempts: i64) -> i64 {
    let doublings = attempts.saturating_sub(1).clamp(0, 30) as u32;
    ATTACHMENT_REPAIR_BASE_BACKOFF_SECS
        .saturating_mul(1i64 << doublings)
        .min(ATTACHMENT_REPAIR_MAX_BACKOFF_SECS)
}

/// Count one failed repair of `row_id` and push its next attempt out by
/// [`attachment_repair_backoff_secs`], returning the attempt count.
pub fn note_attachment_repair_failure(
    store: &Store,
    row_id: i64,
    error: &str,
    now: i64,
) -> Result<i64> {
    let conn = store.conn();
    let attempts: i64 = conn
        .query_row(
            "INSERT INTO attachment_repairs (message_row, attempts, retry_at, last_error)
             VALUES (?1, 1, NULL, ?2)
             ON CONFLICT (message_row) DO UPDATE SET
                attempts = attachment_repairs.attempts + 1,
                last_error = excluded.last_error
             RETURNING attempts",
            rusqlite::params![row_id, error],
            |row| row.get(0),
        )
        .context("counting the failed attachment repair")?;
    conn.execute(
        "UPDATE attachment_repairs SET retry_at = ?2 WHERE message_row = ?1",
        rusqlite::params![row_id, now + attachment_repair_backoff_secs(attempts)],
    )
    .context("scheduling the next attachment repair")?;
    Ok(attempts)
}

// ---------------------------------------------------------------------------
// Inline images of rows an older build stored (PERSO-165)
// ---------------------------------------------------------------------------

/// How many messages [`classify_inline_from_raw`] classifies in one pass. A
/// local parse of the raw message each, so a store of a few thousand messages
/// with attachments converges in a handful of passes without one of them
/// stalling on it.
pub const INLINE_CLASSIFICATIONS_PER_PASS: usize = 200;

/// How many messages of one mailbox the Graph inline pass asks the server
/// about in one pass: one attachment metadata request each, about 1.3 KB and
/// 0.1 s (measured on evoqs, PERSO-165), so a pass spends about five seconds
/// a mailbox on it until the rows an older build stored are through.
pub const INLINE_LOOKUPS_PER_PASS: usize = 50;

/// One `attachment` reference of a row the backfill classifies.
struct StoredAttachment {
    ordinal: i64,
    hash: String,
    filename: Option<String>,
}

/// The `attachment` references of `row_id` no build has classified yet, in
/// ordinal order.
fn unclassified_attachments(store: &Store, row_id: i64) -> Result<Vec<StoredAttachment>> {
    let mut stmt = store.conn().prepare(
        "SELECT ordinal, hash, filename FROM message_blobs
         WHERE message_row = ?1 AND kind = 'attachment' AND is_inline IS NULL
         ORDER BY ordinal",
    )?;
    let rows = stmt.query_map([row_id], |row| {
        Ok(StoredAttachment {
            ordinal: row.get(0)?,
            hash: row.get(1)?,
            filename: row.get(2)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("reading a row's unclassified attachments")
}

/// Whether a stored attachment is the iMIP sidecar, which is never inline.
fn is_sidecar(att: &StoredAttachment) -> bool {
    att.filename.as_deref() == Some(crate::parse::CALENDAR_SIDECAR_NAME)
}

/// Write the `marks` of `row_id`'s attachment references, keyed by ordinal,
/// and recompute its `has_attachments` from them, in `tx`.
///
/// Only a reference still unclassified is written, so a concurrent ingest
/// that rewrote the row keeps what it wrote. `has_attachments` is what
/// [`has_real_attachments`] answers for the row's references as they now
/// stand: a reference still unclassified counts as a real attachment, the
/// listing it had before, and `server_claim` (an attachment the server lists
/// that the store never holds, on Graph) counts as one too.
fn write_inline_marks(
    tx: &Transaction<'_>,
    row_id: i64,
    marks: &[(i64, InlineMark)],
    server_claim: bool,
) -> Result<()> {
    for (ordinal, mark) in marks {
        tx.execute(
            "UPDATE message_blobs SET content_id = ?3, is_inline = ?4
             WHERE message_row = ?1 AND kind = 'attachment' AND ordinal = ?2
               AND is_inline IS NULL",
            rusqlite::params![row_id, ordinal, mark.content_id, mark.is_inline as i64],
        )
        .context("recording an attachment's inline mark")?;
    }
    tx.execute(
        "UPDATE messages SET has_attachments = ?2 OR EXISTS (
            SELECT 1 FROM message_blobs
            WHERE message_row = ?1 AND kind = 'attachment' AND IFNULL(is_inline, 0) = 0)
         WHERE id = ?1
           AND EXISTS (SELECT 1 FROM message_blobs
                       WHERE message_row = ?1 AND kind = 'attachment')",
        rusqlite::params![row_id, server_claim],
    )
    .context("recomputing a row's attachment flag")?;
    Ok(())
}

/// Classify the attachment references of up to `limit` rows of `account`
/// that carry their raw message and that an older build stored without
/// `is_inline`, newest rows first, returning the rows it classified, whose
/// attachment flag it computed again.
///
/// The backfill of PERSO-165 for every row with a raw message (IMAP, and the
/// outbox's Sent copies on either backend): the raw is parsed as ingest
/// parses it, every attachment is marked by the rule ingest applies, and each
/// mark goes to the stored reference with the same bytes (a multiset match by
/// content hash, so two parts with one name are told apart). A reference no
/// parsed part matches, and every reference of a row whose raw is unreadable,
/// is marked not inline, which is how it was listed before; the set therefore
/// only shrinks and the pass converges. Local only: no server is asked.
pub fn classify_inline_from_raw(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    limit: usize,
) -> Result<Vec<crate::store::write::MutatedRow>> {
    let rows: Vec<crate::store::write::MutatedRow> = {
        let mut stmt = store.conn().prepare(
            "SELECT m.id, m.message_id, m.mailbox, m.uid FROM messages m
             WHERE m.account = ?1 AND m.raw_blob IS NOT NULL
               AND EXISTS (SELECT 1 FROM message_blobs b
                           WHERE b.message_row = m.id AND b.kind = 'attachment'
                             AND b.is_inline IS NULL)
             ORDER BY m.id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(rusqlite::params![account, limit as i64], mutated_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("reading the rows owed an inline classification")?
    };
    let mut classified = Vec::with_capacity(rows.len());
    for row in rows {
        let row_id = row.id;
        let stored = unclassified_attachments(store, row_id)?;
        let parsed = crate::store::read::load_raw(store, blobs, row_id)
            .and_then(|raw| crate::parse::parse_rfc822_to_fetched_email(&raw));
        let mut by_hash: std::collections::HashMap<String, std::collections::VecDeque<InlineMark>> =
            std::collections::HashMap::new();
        if let Some(email) = parsed.as_ref() {
            let html_lower = email.html_body.as_deref().map(str::to_ascii_lowercase);
            for att in &email.attachments {
                by_hash
                    .entry(BlobHash::of(&att.content).as_str().to_string())
                    .or_default()
                    .push_back(InlineMark::of(html_lower.as_deref(), att));
            }
        }
        let marks: Vec<(i64, InlineMark)> = stored
            .iter()
            .map(|att| {
                let mark = if is_sidecar(att) {
                    None
                } else {
                    by_hash.get_mut(&att.hash).and_then(|q| q.pop_front())
                };
                (att.ordinal, mark.unwrap_or_else(InlineMark::none))
            })
            .collect();
        classified.push((row, marks));
    }
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the inline classification transaction")?;
    for (row, marks) in &classified {
        write_inline_marks(&tx, row.id, marks, false)?;
    }
    tx.commit()
        .context("committing the inline classification")?;
    Ok(classified.into_iter().map(|(row, _)| row).collect())
}

/// The `(id, message_id, mailbox, uid)` a query selects, in that order.
fn mutated_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<crate::store::write::MutatedRow> {
    Ok(crate::store::write::MutatedRow {
        id: row.get(0)?,
        message_id: row.get(1)?,
        mailbox: row.get(2)?,
        uid: row.get(3)?,
    })
}

/// How many rows [`rewrite_stored_addresses`] reads in one pass: a header
/// parse of the raw message each, so a store of tens of thousands of
/// messages is through in a few dozen passes.
pub const ADDRESS_REWRITES_PER_PASS: usize = 1000;

/// Store the address headers of up to `limit` rows an earlier build wrote as
/// ingest now stores them, parsed from the raw message before decoding
/// ([`crate::parse::address_headers`], PERSO-261), newest rows first;
/// returns the rows that changed.
///
/// An earlier build stored them decoded, where a `(` or a `"` an
/// encoded-word decoded to reads as syntax, so a blocked sender's mail could
/// name no mailbox or another one. Only a header whose raw value holds an
/// encoded-word is written again ([`crate::parse::encoded_address_header`]):
/// any other keeps what the row holds, decoding having changed nothing in
/// it. The rows still owed are those with a raw message below the row id
/// `meta` keeps ([`crate::store::schema::META_ADDRESSES_REWRITTEN_BELOW`]):
/// a row ingested
/// since needs none, and one rewritten again is rewritten to the same text. A
/// row whose raw blob was evicted keeps what it holds, read by
/// [`crate::parse::mailbox_addresses`]'s rule for decoded text, and the
/// update only lands on a row still holding the raw it was computed from. The
/// search index keeps the old `from_` text, whose words are the same. Local
/// only: no server is asked.
pub fn rewrite_stored_addresses(
    store: &Store,
    blobs: &BlobStore,
    limit: usize,
) -> Result<Vec<crate::store::write::MutatedRow>> {
    use crate::store::schema::{get_meta, set_meta, META_ADDRESSES_REWRITTEN_BELOW};
    let below: i64 = match get_meta(store.conn(), META_ADDRESSES_REWRITTEN_BELOW)? {
        Some(below) => below.parse().unwrap_or(0),
        None => store
            .conn()
            .query_row("SELECT IFNULL(MAX(id), 0) + 1 FROM messages", [], |row| {
                row.get(0)
            })
            .context("reading the highest message row")?,
    };
    if below <= 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<(crate::store::write::MutatedRow, String)> = {
        let mut stmt = store.conn().prepare(
            "SELECT id, message_id, mailbox, uid, raw_blob FROM messages
             WHERE id < ?1 AND raw_blob IS NOT NULL
             ORDER BY id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(rusqlite::params![below, limit as i64], |row| {
            Ok((mutated_row(row)?, row.get(4)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("reading the rows owed an address rewrite")?
    };
    let mut rewrites = Vec::with_capacity(rows.len());
    for (row, raw_hash) in &rows {
        let Some(raw) = crate::store::read::load_raw(store, blobs, row.id) else {
            continue;
        };
        let Ok((headers, _)) = mailparse::parse_headers(&raw) else {
            continue;
        };
        // From, To, Cc, Reply-To and Bcc, as the columns below.
        let encoded = crate::parse::ADDRESS_HEADER_NAMES
            .map(|name| crate::parse::encoded_address_header(&headers, name));
        if encoded.iter().any(Option::is_some) {
            rewrites.push((row, raw_hash, encoded));
        }
    }
    let next = match rows.last() {
        Some((last, _)) if rows.len() == limit => last.id,
        _ => 0,
    };
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the address rewrite transaction")?;
    let mut changed = Vec::new();
    for (row, raw_hash, [from, to, cc, reply_to, bcc]) in &rewrites {
        // A `NULL` parameter is a header with no encoded-word: its column is
        // kept.
        let written = tx
            .execute(
                "UPDATE messages SET from_ = IFNULL(?3, from_), to_ = IFNULL(?4, to_),
                        cc = IFNULL(?5, cc), reply_to = IFNULL(?6, reply_to),
                        bcc = IFNULL(?7, bcc)
                 WHERE id = ?1 AND raw_blob = ?2
                   AND (from_ IS NOT IFNULL(?3, from_) OR to_ IS NOT IFNULL(?4, to_)
                        OR cc IS NOT IFNULL(?5, cc)
                        OR reply_to IS NOT IFNULL(?6, reply_to)
                        OR bcc IS NOT IFNULL(?7, bcc))",
                rusqlite::params![row.id, raw_hash, from, to, cc, reply_to, bcc],
            )
            .context("rewriting a row's address headers")?;
        if written > 0 {
            changed.push((*row).clone());
        }
    }
    set_meta(&tx, META_ADDRESSES_REWRITTEN_BELOW, &next.to_string())?;
    tx.commit().context("committing the address rewrite")?;
    Ok(changed)
}

/// A row without a raw message whose attachments the Graph inline pass owes
/// a look (PERSO-165).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineLookupCandidate {
    pub row_id: i64,
    pub uid: i64,
    pub message_id: String,
}

/// The rows of `(account, mailbox)` without a raw message that hold an
/// attachment reference no build has classified, newest first, at most
/// `limit` of them.
///
/// Every Graph ingest since PERSO-165 classifies what it stores, so these are
/// the rows an older build wrote, and [`apply_inline_metadata`] classifies
/// every reference it is handed: the set only shrinks. The iMIP sidecar alone
/// does not make a row a candidate (it is never inline, and the readers serve
/// it the same either way), and a row parked on a negative UID is skipped as
/// the attachment repair skips it.
pub fn inline_lookup_candidates(
    store: &Store,
    account: &str,
    mailbox: &str,
    limit: usize,
) -> Result<Vec<InlineLookupCandidate>> {
    let mut stmt = store.conn().prepare(
        "SELECT m.id, m.uid, m.message_id FROM messages m
         WHERE m.account = ?1 AND m.mailbox = ?2 AND m.raw_blob IS NULL AND m.uid > 0
           AND EXISTS (SELECT 1 FROM message_blobs b
                       WHERE b.message_row = m.id AND b.kind = 'attachment'
                         AND b.is_inline IS NULL AND b.filename IS NOT ?3)
         ORDER BY m.date_sort DESC, m.id DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        rusqlite::params![
            account,
            mailbox,
            crate::parse::CALENDAR_SIDECAR_NAME,
            limit as i64
        ],
        |row| {
            Ok(InlineLookupCandidate {
                row_id: row.get(0)?,
                uid: row.get(1)?,
                message_id: row.get(2)?,
            })
        },
    )?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("reading the inline lookup candidates")
}

/// One entry of a Graph attachment metadata listing: its name as the server
/// sends it, its `contentId`, and whether it is a `fileAttachment`, in the
/// server's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerAttachment {
    pub name: String,
    pub content_id: Option<String>,
    /// A `fileAttachment`, the only kind ingest stores. An attached Outlook
    /// item or a cloud link is never stored, so it pairs with no reference,
    /// but it is a real attachment and keeps the row's paperclip.
    pub is_file: bool,
}

/// Classify the unclassified attachment references of `row_id` from the
/// server's metadata listing of its file attachments (PERSO-165).
///
/// The stored references were written from the same listing, in its order,
/// under the sanitised name, minus the zero-byte placeholders and the lifted
/// invite, so each reference is paired with the next server entry of its
/// name. The rule is ingest's ([`crate::parse::is_inline_image`]): the
/// blob's bytes are read only for a reference whose id the HTML body
/// references. `server` `None` says the server no longer lists the message:
/// every reference is then marked not inline, which is how it was listed
/// before, so the row leaves the candidate set either way. An entry that is
/// no file attachment pairs with nothing and keeps the paperclip, as Graph's
/// `hasAttachments` keeps it at ingest. A changed paperclip records the row as
/// updated for the daemon's `list.patch` once it committed.
pub fn apply_inline_metadata(
    store: &Store,
    blobs: &BlobStore,
    row_id: i64,
    server: Option<&[ServerAttachment]>,
) -> Result<()> {
    let stored = unclassified_attachments(store, row_id)?;
    let html_lower =
        crate::store::read::load_html(store, blobs, row_id).map(|html| html.to_ascii_lowercase());
    let server_claim = server.is_some_and(|s| s.iter().any(|entry| !entry.is_file));
    let server: Vec<&ServerAttachment> = server
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.is_file)
        .collect();
    let mut next = 0usize;
    let mut marks = Vec::with_capacity(stored.len());
    for att in &stored {
        let filename = att.filename.as_deref().unwrap_or_default();
        let matched = if is_sidecar(att) {
            None
        } else {
            server[next..]
                .iter()
                .position(|s| crate::parse::sanitize_attachment_filename(&s.name) == filename)
                .map(|at| {
                    next += at + 1;
                    server[next - 1]
                })
        };
        let mark = match matched {
            None => InlineMark::none(),
            Some(entry) => {
                let content_id = entry
                    .content_id
                    .as_deref()
                    .map(crate::parse::normalize_cid)
                    .filter(|cid| !cid.is_empty());
                let referenced = match (html_lower.as_deref(), content_id.as_deref()) {
                    (Some(html), Some(cid)) => crate::parse::html_references_cid(html, cid),
                    _ => false,
                };
                let is_inline = referenced
                    && crate::store::read::read_blob(blobs, row_id, &att.hash).is_some_and(
                        |bytes| crate::parse::image_media_type(filename, &bytes).is_some(),
                    );
                InlineMark {
                    content_id,
                    is_inline,
                }
            }
        };
        marks.push((att.ordinal, mark));
    }
    // Begun before the commit, as the attachment repair's is.
    let pending = crate::sync::listeners::begin(store.path());
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the inline metadata transaction")?;
    let paperclip = |tx: &Transaction<'_>| -> Result<Option<bool>> {
        tx.query_row(
            "SELECT has_attachments FROM messages WHERE id = ?1",
            [row_id],
            |row| row.get(0),
        )
        .optional()
        .context("reading the row's attachment flag")
    };
    let before = paperclip(&tx)?;
    write_inline_marks(&tx, row_id, &marks, server_claim)?;
    let listed = if paperclip(&tx)? == before {
        None
    } else {
        listed_row(&tx, row_id)?
    };
    tx.commit().context("committing the inline metadata")?;
    if let Some(listed) = listed {
        record_updated(pending, row_id, listed);
    }
    Ok(())
}

/// Queue for the attachment repair, once per store, every row without a raw
/// message whose HTML body references a `cid:` part and which holds no
/// attachment reference, returning how many were queued.
///
/// Those are the inline-only Graph messages an older build stored: Graph's
/// `hasAttachments` is false for them, so before 88342da1 their attachment
/// list was never fetched and their images render broken. The repair
/// ([`attachment_repair_candidates`]) is what fetches them; this gives each
/// such row a due repair row (`retry_at` 0), which is what makes it a
/// candidate without touching its `has_attachments`. A row the repair already
/// knows is left to it. The sweep reads the HTML blob of every such row, so it
/// is stamped in `meta` ([`crate::store::schema::META_INLINE_ONLY_SWEPT`])
/// with the queue in one transaction and runs once per file; a store this
/// build created is stamped at birth.
pub fn mark_inline_only_rows(store: &Store, blobs: &BlobStore, account: &str) -> Result<usize> {
    use crate::store::schema::{get_meta, set_meta, META_INLINE_ONLY_SWEPT};
    if get_meta(store.conn(), META_INLINE_ONLY_SWEPT)?.is_some() {
        return Ok(0);
    }
    let rows: Vec<(i64, String)> = {
        let mut stmt = store.conn().prepare(
            "SELECT m.id, b.hash FROM messages m
             JOIN message_blobs b ON b.message_row = m.id AND b.kind = 'html'
             WHERE m.account = ?1 AND m.raw_blob IS NULL AND m.uid > 0
               AND NOT EXISTS (SELECT 1 FROM message_blobs a
                               WHERE a.message_row = m.id AND a.kind = 'attachment')
               AND NOT EXISTS (SELECT 1 FROM attachment_repairs r
                               WHERE r.message_row = m.id)",
        )?;
        let rows = stmt.query_map([account], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("reading the rows that may owe inline parts")?
    };
    let owed: Vec<i64> = rows
        .into_iter()
        .filter(|(row_id, hash)| {
            crate::store::read::read_blob(blobs, *row_id, hash)
                .is_some_and(|html| html.windows(4).any(|w| w.eq_ignore_ascii_case(b"cid:")))
        })
        .map(|(row_id, _)| row_id)
        .collect();
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the inline-only sweep transaction")?;
    for row_id in &owed {
        tx.execute(
            "INSERT OR IGNORE INTO attachment_repairs (message_row, attempts, retry_at)
             VALUES (?1, 0, 0)",
            [row_id],
        )
        .context("queueing an inline-only row for the attachment repair")?;
    }
    set_meta(&tx, META_INLINE_ONLY_SWEPT, "1")?;
    tx.commit().context("committing the inline-only sweep")?;
    Ok(owed.len())
}

/// A row an older build ingested without the server's threading signals, a
/// Graph row (PERSO-147) or a Gmail one (PERSO-211): its `id` and its
/// `Message-ID`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RethreadCandidate {
    pub row_id: i64,
    pub message_id: String,
}

/// The rows of `(account, mailbox)` the Graph re-thread owes a look, oldest
/// first.
///
/// A row with no raw message came from Graph (IMAP and the outbox both keep
/// the bytes), and a `NULL` `conversation_id` says no build has asked the
/// server for its signals yet: every Graph ingest since PERSO-147 writes the
/// column, the empty string when the server named no conversation. The
/// re-thread writes it too, so the set only shrinks and the repair is a
/// one-shot per row. Oldest first, so a parent is usually re-threaded before
/// its reply; the merge in [`rethread_rows`] makes the order a matter of
/// fewer writes, not of the result.
pub fn rethread_candidates(
    store: &Store,
    account: &str,
    mailbox: &str,
) -> Result<Vec<RethreadCandidate>> {
    let mut stmt = store.conn().prepare(
        "SELECT id, message_id FROM messages
         WHERE account = ?1 AND mailbox = ?2 AND raw_blob IS NULL AND conversation_id IS NULL
         ORDER BY date_sort, id",
    )?;
    let rows = stmt.query_map((account, mailbox), |row| {
        Ok(RethreadCandidate {
            row_id: row.get(0)?,
            message_id: row.get(1)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("reading the re-thread candidates")
}

/// The rows of `(account, mailbox)` the Gmail re-thread owes a look, oldest
/// first, each with the UID the server is asked about it by (PERSO-211).
///
/// A `NULL` `conversation_id` on a Gmail account's row says no build has
/// threaded it by its Gmail thread yet: every whole-message fetch from a
/// Gmail server writes the column of the row it inserts since PERSO-211, and
/// the re-thread writes it of every row it is handed, the empty string for
/// one it got no thread id for, so the re-thread itself only shrinks the
/// set. A download is what adds to it: an ingest that updates a row leaves
/// its `NULL` standing, and makes a row settled with the empty string `NULL`
/// again when it brings an id ([`ingest_in_tx`]), so a row an older build
/// stored is owed until a re-thread has asked about it by a UID that names
/// its message. Only a row on a UID a server issues is one: a row parked on
/// the `-id` move sentinel or filed under [`graph_uid`] has no UID to be
/// asked about by, and is owed from the pass that binds it to one. A UID in
/// that range need not be one the server's current numbering holds: a pass
/// over a renumbered mailbox that downloads a window leaves the rows below
/// it on their old UIDs, which the server answers nothing for. The caller is
/// what knows the account is Gmail; on any other IMAP account every row
/// would be a candidate.
pub fn rethread_candidates_by_uid(
    store: &Store,
    account: &str,
    mailbox: &str,
) -> Result<Vec<(u32, RethreadCandidate)>> {
    let mut stmt = store.conn().prepare(
        "SELECT uid, id, message_id FROM messages
         WHERE account = ?1 AND mailbox = ?2 AND conversation_id IS NULL
           AND uid BETWEEN 1 AND ?3
         ORDER BY date_sort, id",
    )?;
    let rows = stmt.query_map((account, mailbox, i64::from(u32::MAX)), |row| {
        Ok((
            row.get(0)?,
            RethreadCandidate {
                row_id: row.get(1)?,
                message_id: row.get(2)?,
            },
        ))
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("reading the re-thread candidates")
}

/// What one re-thread pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RethreadTally {
    /// Rows that received their signals from the server.
    pub updated: usize,
    /// Of those, rows whose thread changed, with every row of their old thread.
    pub merged: usize,
    /// Rows the server listing did not name, settled with an empty
    /// `conversation_id` so they are not asked about again.
    pub settled: usize,
}

/// Give the `candidates` the threading signals the server answered in
/// `hints` (keyed by trimmed `Message-ID`) and re-thread them, in one
/// transaction (PERSO-147).
///
/// A row's thread is resolved as ingest resolves a new one: its headers
/// first, then its conversation, and when both name nothing it keeps the
/// thread it has. When that thread differs from the one the row holds, every
/// row of the old thread moves with it: the old thread is the row's own
/// conversation of one, its other copies and the replies already threaded
/// onto it, and all of them belong where the row goes. That merge is what
/// makes the order of the rows irrelevant: a reply re-threaded before its
/// parent moves to the parent's thread, and a parent re-threaded before its
/// reply pulls nothing, so the reply joins it on its own turn.
///
/// `listing_complete` says the server listing behind `hints` covered the
/// whole folder; only then is a candidate it does not name settled with an
/// empty `conversation_id`, since a cut-short listing proves nothing about
/// the rest. Bodies, blobs, flags and the FTS index are not touched.
pub fn rethread_rows(
    store: &Store,
    account: &str,
    candidates: &[RethreadCandidate],
    hints: &std::collections::HashMap<String, ThreadHints>,
    listing_complete: bool,
) -> Result<RethreadTally> {
    rethread_with(
        store,
        account,
        candidates,
        |candidate| hints.get(candidate.message_id.trim()),
        listing_complete,
    )
}

/// [`rethread_rows`], with `hints` keyed by the candidate's row id
/// (PERSO-211): what a server that was asked about each row's own copy
/// answered, Gmail by UID. Two copies of one `Message-ID` in a mailbox are
/// two rows and may sit in two Gmail threads, so the `Message-ID` Graph's
/// listing is keyed by would hand both the id of one.
pub fn rethread_rows_by_id(
    store: &Store,
    account: &str,
    candidates: &[RethreadCandidate],
    hints: &std::collections::HashMap<i64, ThreadHints>,
    listing_complete: bool,
) -> Result<RethreadTally> {
    rethread_with(
        store,
        account,
        candidates,
        |candidate| hints.get(&candidate.row_id),
        listing_complete,
    )
}

/// The re-thread both entry points above share, `hint_of` answering the
/// signals the server gave for one candidate.
///
/// Each row a merge moves is recorded, once the transaction committed, as a
/// [`crate::sync::ListedChange::Rethreaded`] naming the key it left, so the daemon
/// publishes the `conversation.patch` of both conversations (D3j); begun
/// before the commit, as every listed write is.
fn rethread_with<'h>(
    store: &Store,
    account: &str,
    candidates: &[RethreadCandidate],
    hint_of: impl Fn(&RethreadCandidate) -> Option<&'h ThreadHints>,
    listing_complete: bool,
) -> Result<RethreadTally> {
    let mut tally = RethreadTally::default();
    let pending = crate::sync::listeners::begin(store.path());
    let mut moved: Vec<Rethreaded> = Vec::new();
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the re-thread transaction")?;
    for candidate in candidates {
        let Some(hint) = hint_of(candidate) else {
            if listing_complete {
                tx.execute(
                    "UPDATE messages SET conversation_id = '' WHERE id = ?1
                     AND conversation_id IS NULL",
                    [candidate.row_id],
                )
                .context("settling a re-thread candidate")?;
                tally.settled += 1;
            }
            continue;
        };
        let conversation = hint.conversation_id.clone().unwrap_or_default();
        // The row as it is now: an earlier candidate's merge may have moved it.
        let (old_thread, in_reply_to, references): (
            Option<String>,
            Option<String>,
            Option<String>,
        ) = tx
            .query_row(
                "SELECT thread_id, in_reply_to, references_ FROM messages WHERE id = ?1",
                [candidate.row_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .context("reading a re-thread candidate")?;
        // A header the row already holds is the one its own bytes carried.
        let in_reply_to = in_reply_to.or_else(|| hint.in_reply_to.clone());
        let references = references.or_else(|| hint.references.clone());
        tx.execute(
            "UPDATE messages SET in_reply_to = ?2, references_ = ?3, conversation_id = ?4
             WHERE id = ?1",
            rusqlite::params![candidate.row_id, in_reply_to, references, conversation],
        )
        .context("recording a row's threading signals")?;
        tally.updated += 1;

        let resolved = match thread_from_headers(&tx, account, &in_reply_to, &references)? {
            Some(thread) => Some(thread),
            None => {
                thread_from_conversation(&tx, account, Some(&conversation), Some(candidate.row_id))?
            }
        };
        let Some(new_thread) = resolved else {
            continue;
        };
        match old_thread {
            Some(old) if old == new_thread => {}
            Some(old) => {
                let mut leaving = tx.prepare_cached(
                    "SELECT id, message_id, mailbox, thread_id FROM messages
                     WHERE account = ?1 AND thread_id = ?2 ORDER BY id",
                )?;
                for row in leaving.query_map((account, &old), rethreaded_from_sql)? {
                    moved.push(row?);
                }
                tx.execute(
                    "UPDATE messages SET thread_id = ?3 WHERE account = ?1 AND thread_id = ?2",
                    rusqlite::params![account, old, new_thread],
                )
                .context("merging a re-threaded conversation")?;
                tally.merged += 1;
            }
            None => {
                moved.push(
                    tx.query_row(
                        "SELECT id, message_id, mailbox, thread_id FROM messages WHERE id = ?1",
                        [candidate.row_id],
                        rethreaded_from_sql,
                    )
                    .context("reading a re-threaded row")?,
                );
                tx.execute(
                    "UPDATE messages SET thread_id = ?2 WHERE id = ?1",
                    rusqlite::params![candidate.row_id, new_thread],
                )
                .context("threading a re-threaded row")?;
                tally.merged += 1;
            }
        }
    }
    tx.commit()
        .context("committing the re-thread transaction")?;
    pending.record(crate::sync::ListedChanges {
        rows: moved
            .into_iter()
            .map(|row| crate::sync::Listed {
                id: row.id,
                message_id: row.message_id,
                mailbox: row.mailbox,
                change: crate::sync::ListedChange::Rethreaded,
                thread: Some(row.from),
            })
            .collect(),
        ..Default::default()
    });
    Ok(tally)
}

/// Of `vanished`, the UIDs whose rows are old enough for the prune to delete.
///
/// This is the answer to a row the server has never listed under the identity
/// the store gave it. The shape came from Graph, and IMAP runs it too since
/// #0072 widened its diff to the whole mailbox: the placeholder a Sent copy is
/// filed under is no longer kept safe by a window clamp alone. A Graph send
/// over [`crate::graph::MIME_SEND_MAX_BASE64_BYTES`] falls back to the JSON
/// `sendMail`, which transmits no `Message-ID` (Exchange stamps its own
/// `internetMessageId`), so [`crate::outbox::ingest_sent_copy`] files the local
/// copy under [`graph_uid`] of *our* id, which no Sent enumeration will ever
/// return. Every pass therefore sees it as vanished, and pruning it releases
/// the raw MIME blob: the only copy, because Graph never returns RFC822, so
/// "show source" for that message dies with it (#0065). Since PERSO-144 the
/// MIME route, every other Graph send, carries our `Message-ID`, so the synced
/// Sent copy keys on the same [`graph_uid`] and lands on the local row.
///
/// The guard, rather than exempting the `sent` role: the local row is a
/// duplicate of the server's copy once Exchange files it, and the prune is what
/// clears it. Exempting the role would trade a rare permanent data loss for one
/// permanent duplicate row per message ever sent through Graph. Delaying the
/// prune by one poll cycle keeps both properties: the copy survives the window
/// where the server has not filed it yet, and a later pass still tidies up.
///
/// The age is the row's `date_sort` (its `Date:` header) because the store has
/// no ingest timestamp; for a message this client just composed the two are the
/// same instant. The cost is that a message *received* in the last few minutes
/// and deleted on the server keeps its row for one more cycle, which the next
/// pass corrects. That equivalence is a coupling worth naming: it holds only
/// while a locally-composed message is ingested at the moment it is dated, so a
/// future offline or retry queue on the Graph send path (#0063) would ingest a
/// copy dated hours earlier, past the window, and hand the guard back the exact
/// data loss it exists to prevent. A real ingest timestamp is the fix at that
/// point.
///
/// A row whose date cannot be read (a query error, as opposed to no such row)
/// is held back rather than pruned: the guard is about not deleting a message
/// on incomplete information, and a failed lookup is the least complete
/// information there is (#0065 follow-up).
pub fn prunable_uids(
    store: &Store,
    account: &str,
    mailbox: &str,
    vanished: &[i64],
    now: i64,
) -> Vec<i64> {
    let mut prunable = Vec::with_capacity(vanished.len());
    let mut held_back = 0;
    for &uid in vanished {
        let date_sort: i64 = match store.conn().query_row(
            "SELECT IFNULL(date_sort, 0) FROM messages
             WHERE account = ?1 AND mailbox = ?2 AND uid = ?3",
            rusqlite::params![account, mailbox, uid],
            |row| row.get(0),
        ) {
            Ok(date_sort) => date_sort,
            // No row: nothing to hold back, and the delete is a no-op.
            Err(rusqlite::Error::QueryReturnedNoRows) => 0,
            Err(e) => {
                warn!(
                    "Could not read the date of uid {uid} in '{mailbox}' ({e}); \
                     holding it back from the prune"
                );
                held_back += 1;
                continue;
            }
        };
        if too_fresh_to_prune(date_sort, now) {
            held_back += 1;
        } else {
            prunable.push(uid);
        }
    }
    if held_back > 0 {
        info!(
            "Held {held_back} freshly-dated row(s) back from the prune of '{mailbox}': \
             a just-sent or just-arrived message the server may not have filed yet"
        );
    }
    prunable
}

/// Drop the rows of `mailbox` whose UIDs the server no longer lists, returning
/// how many went.
///
/// On the IMAP side the set comes from [`crate::imap_client::vanished_uids`],
/// which diffs against the mailbox's whole `UID SEARCH ALL` listing and clamps
/// only at `UIDNEXT - 1`, above which sit this client's own placeholder rows.
/// The Graph side enumerates the whole folder every pass and needs no clamp,
/// and its UIDs are the 63-bit [`graph_uid`] hashes rather than IMAP's `u32`:
/// hence the generic width. Both are gated by [`pass_may_prune`] and filtered
/// by [`prunable_uids`] before they get here.
///
/// Delete is the whole of it: there is no tombstone and no attempt to guess
/// where the message went. The store is a droppable cache in front of the
/// server (see [`crate::store::write`]), and a message archived in another
/// client is re-ingested under the destination mailbox by the same sync, so
/// deleting the source row leaves exactly the one row the server has. That
/// ordering is the caller's to keep: the sync ingests every target mailbox
/// first and prunes afterwards (see [`crate::imap_client::sync_mailboxes`]),
/// because pruning the inbox before the archive pass runs would leave the
/// message with no row anywhere. A row the user is previewing can go out from
/// under them, which is the row-id reuse hazard the write path already
/// documents; the list is rebuilt from the store after every sync, which is
/// where a stale reference is dropped.
///
/// Best-effort by construction: a row that refuses to delete is logged and the
/// rest still go, so there is no error to return.
pub fn prune_vanished<U>(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    mailbox: &str,
    vanished: &[U],
) -> usize
where
    U: Copy + Into<i64> + std::fmt::Display,
{
    prune_vanished_rows(store, blobs, account, mailbox, vanished).len()
}

/// A row [`prune_vanished_rows`] deleted, as its `list.patch` `remove` names
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedRow {
    /// The row, as it was.
    pub row: ChangedRow,
    /// Its `ord`, `[date_sort, id]`, before the delete.
    pub ord: [i64; 2],
    /// Its conversation key before the delete (D3h).
    pub thread: String,
}

/// [`prune_vanished`], answering the rows it deleted.
pub fn prune_vanished_rows<U>(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    mailbox: &str,
    vanished: &[U],
) -> Vec<PrunedRow>
where
    U: Copy + Into<i64> + std::fmt::Display,
{
    let mut pruned = Vec::new();
    for uid in vanished {
        match crate::store::write::delete_by_uid_dated(
            store,
            blobs,
            account,
            mailbox,
            (*uid).into(),
        ) {
            Ok(Some(deleted)) => {
                let (date, id) = crate::store::window::key_of(deleted.date_sort, deleted.row.id);
                pruned.push(PrunedRow {
                    row: ChangedRow {
                        id: deleted.row.id,
                        message_id: deleted.row.message_id,
                    },
                    ord: [date, id],
                    thread: deleted.thread,
                });
            }
            Ok(None) => {}
            Err(e) => warn!("Failed to prune UID {uid} from '{mailbox}': {e:#}"),
        }
    }
    if !pruned.is_empty() {
        info!(
            "Pruned {} row(s) from '{mailbox}': no longer listed there by the server",
            pruned.len()
        );
    }
    pruned
}

/// What the store already holds for a mailbox, and the UIDVALIDITY it holds it
/// under.
///
/// The pair travels together because a UID means nothing on its own: after a
/// server-side renumbering the same numbers are handed out again to different
/// messages, so a skip list carried across a UIDVALIDITY change makes the fetch
/// skip bodies it has never seen while a stale row keeps the old content under
/// the recycled number. [`KnownUids::resolve`] is where that is caught.
#[derive(Debug, Clone, Default)]
pub struct KnownUids {
    /// UIDs the store holds for this mailbox.
    pub uids: std::collections::HashSet<i64>,
    /// UIDVALIDITY recorded by the fetch that last wrote those rows, when the
    /// store has a cursor for the mailbox at all.
    pub uidvalidity: Option<i64>,
    /// The arrival mark a previous pass left behind: a UID above which some
    /// message the server lists is still not in the store, so the prune stays
    /// suspended until a pass reaches through it (#0072). `None` when the last
    /// pass brought every arrival in. Meaningless across a UIDVALIDITY change,
    /// like the UID set it travels with.
    pub arrival_mark: Option<u32>,
    /// The top of the mailbox as of the last recorded pass (`sync_cursors.last_uid`),
    /// and `None` when the store has no cursor row for it at all.
    ///
    /// That `None` is the whole point: it is the only way to tell first contact
    /// from a mailbox whose local rows are simply gone, and the two must not be
    /// treated alike. A mailbox with history defers when messages land above its
    /// recorded top; one without has no arrivals at all, only backlog (#0072).
    /// A recorded top of 0 is history too, so this is `Some(0)` rather than
    /// `None` when the cursor exists but recorded no UID.
    pub prior_high_water: Option<u32>,
    /// The CONDSTORE `HIGHESTMODSEQ` a previous pass recorded for this mailbox
    /// and the UIDs it vouches for, which is what a `CHANGEDSINCE` flag fetch
    /// resumes from (#0041, PERSO-202).
    ///
    /// `None` means "no delta is possible", and every path that cannot vouch
    /// for a modseq produces it: no cursor row, a server without CONDSTORE, a
    /// pass that looked at no flag, or a UIDVALIDITY reset (which clears the
    /// column outright). The fetch then does the full window, which is the
    /// #0004-safe behaviour.
    ///
    /// A stored 0 is treated as absent ([`ModseqMark`]): RFC 7162
    /// mod-sequences start at 1, so 0 is either a server that answered nothing
    /// or a column that was never written, and neither is a resume point.
    pub highest_modseq: Option<ModseqMark>,
    /// The UIDs with no row that a pass has given up on and does not ask for
    /// again yet ([`given_up_uids`], PERSO-333): an IMAP listing leaves them
    /// out of its body download and counts them as covered, so they hold
    /// neither the arrival mark nor the prune. Meaningless across a
    /// UIDVALIDITY change, like the UID set it travels with. Each maps to
    /// the Unix time its retry is due.
    pub given_up: std::collections::BTreeMap<i64, i64>,
}

impl KnownUids {
    /// The UIDs the fetch may skip, given the UIDVALIDITY the server reported
    /// in its SELECT response, plus whether a reset was detected.
    ///
    /// A mismatch empties the skip list: every UID in the window is refetched,
    /// and ingest then either UPSERTs the row that holds the recycled UID or
    /// rebinds the message through the `message_id` index, keeping its thread
    /// assignment and blob references (see the module docs). Nothing is
    /// deleted here, because "the server renumbered" says nothing about which
    /// messages are gone; that is the reconcile pass's job (#0038).
    ///
    /// No stored UIDVALIDITY (a first sync) and no reported one (a server that
    /// omits it) are both "cannot tell", which leaves the skip list alone.
    pub fn resolve(
        mut self,
        server_uidvalidity: Option<u32>,
    ) -> (std::collections::HashSet<i64>, bool) {
        let reset = matches!(
            (self.uidvalidity, server_uidvalidity),
            (Some(stored), Some(seen)) if stored != seen as i64
        );
        if reset {
            self.uids.clear();
        }
        (self.uids, reset)
    }
}

/// Everything a fetch needs to decide what to skip: the stored UIDs and the
/// UIDVALIDITY they were recorded under.
pub fn known_uids_with_cursor(store: &Store, account: &str, mailbox: &str) -> Result<KnownUids> {
    let cursor = load_mailbox_cursor(store, account, mailbox)?;
    Ok(KnownUids {
        uids: known_uids(store, account, mailbox)?,
        uidvalidity: cursor.as_ref().and_then(|c| c.uidvalidity),
        arrival_mark: cursor
            .as_ref()
            .and_then(|c| c.arrival_mark)
            .and_then(|m| u32::try_from(m).ok()),
        prior_high_water: cursor.as_ref().map(|c| {
            c.last_uid
                .and_then(|uid| u32::try_from(uid).ok())
                .unwrap_or(0)
        }),
        highest_modseq: cursor.as_ref().and_then(|c| c.highest_modseq),
        given_up: given_up_uids(store, account, mailbox, crate::outbox::unix_now()),
    })
}

/// The UIDs already ingested for `(account, mailbox)`, so a fetch can skip
/// bodies it already holds. This is the store-side replacement for the
/// Message-ID scan of the `.md` tree the old sync ran on every pass.
///
/// Callers on the sync path want [`known_uids_with_cursor`] instead: a bare UID
/// set cannot see a UIDVALIDITY reset.
pub fn known_uids(
    store: &Store,
    account: &str,
    mailbox: &str,
) -> Result<std::collections::HashSet<i64>> {
    let mut stmt = store
        .conn()
        .prepare("SELECT uid FROM messages WHERE account = ?1 AND mailbox = ?2")?;
    let rows = stmt.query_map((account, mailbox), |row| row.get::<_, i64>(0))?;
    let mut out = std::collections::HashSet::new();
    for uid in rows {
        out.insert(uid?);
    }
    Ok(out)
}

#[cfg(test)]
mod plan_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// What the daemon's list publisher hears from the stores under `root`,
    /// and the listener to keep alive while the test listens.
    fn listen(
        root: &std::path::Path,
    ) -> (
        std::sync::Arc<crate::sync::listeners::Listener>,
        std::sync::Arc<std::sync::Mutex<Vec<crate::sync::ListedChanges>>>,
    ) {
        let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&heard);
        let listener: std::sync::Arc<crate::sync::listeners::Listener> =
            std::sync::Arc::new(move |_: &std::path::Path, changes| {
                sink.lock().unwrap().push(changes)
            });
        crate::sync::listeners::listen(root, &listener);
        (listener, heard)
    }

    /// The one update of `row` in `mailbox` a repair records.
    fn updated(store: &Store, row: i64, mailbox: &str) -> crate::sync::ListedChanges {
        let message_id: String = store
            .conn()
            .query_row(
                "SELECT message_id FROM messages WHERE id = ?1",
                [row],
                |r| r.get(0),
            )
            .unwrap();
        crate::sync::ListedChanges {
            rows: vec![crate::sync::Listed {
                id: row,
                message_id,
                mailbox: mailbox.to_string(),
                change: crate::sync::ListedChange::Updated,
                thread: None,
            }],
            resets: Vec::new(),
            marked: Vec::new(),
        }
    }

    fn email(subject: &str) -> FetchedEmail {
        FetchedEmail {
            from: "a@example.com".into(),
            to: "b@example.com".into(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: subject.into(),
            date: "Mon, 01 Jan 2024 12:00:00 +0000".into(),
            body_text: "body".into(),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: None,
            attachments: Vec::new(),
            flags: MessageFlags::default(),
            calendar_ics: None,
            event: None,
        }
    }

    #[test]
    fn synthesised_ids_are_deterministic_and_content_bound() {
        let e = email("hello");
        let raw = b"From: a@example.com\r\n\r\nbody\r\n";
        assert_eq!(
            synthesize_message_id(&e, Some(raw)),
            synthesize_message_id(&e, Some(raw))
        );
        assert_ne!(
            synthesize_message_id(&e, Some(raw)),
            synthesize_message_id(&e, Some(b"From: a@example.com\r\n\r\nother\r\n"))
        );
        // The envelope form is used only when there are no raw bytes, and the
        // two forms are different digests of different inputs.
        assert_ne!(
            synthesize_message_id(&e, None),
            synthesize_message_id(&e, Some(raw))
        );

        let id = synthesize_message_id(&e, None);
        assert!(id.starts_with("<sha256-"), "{id}");
        assert!(id.ends_with("@local.invalid>"), "{id}");
        assert_eq!(id.len(), "<sha256-".len() + 16 + "@local.invalid>".len());
    }

    /// A staged batch whose first message releases the last reference to a
    /// blob its second one references: the first commit removes the file the
    /// stage found in place, and the second row still commits over a file.
    #[test]
    fn a_staged_row_commits_over_a_blob_an_earlier_commit_of_its_batch_removed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let input = |uid: i64, email: &'static FetchedEmail| IngestInput {
            account: "acct",
            mailbox: "inbox",
            uid,
            email,
            raw: None,
        };
        let with = |id: &str, body: &str| -> &'static FetchedEmail {
            let mut e = email(id);
            e.message_id = Some(format!("<{id}@example.com>"));
            e.body_text = body.into();
            Box::leak(Box::new(e))
        };
        let shared = BlobHash::of(b"shared body");
        ingest_message(&store, &blobs, &input(1, with("one", "shared body"))).unwrap();
        assert!(blobs.contains(&shared));

        let batch = [
            input(1, with("one", "a new body")),
            input(2, with("two", "shared body")),
        ];
        for staged in stage_blobs(&blobs, &batch) {
            ingest_listed_staged(
                &store,
                &blobs,
                staged.unwrap(),
                &RebindPolicy::Always,
                None,
                &|_| false,
            )
            .unwrap();
        }

        let body_of_two: String = store
            .conn()
            .query_row("SELECT body_blob FROM messages WHERE uid = 2", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(body_of_two, shared.as_str());
        assert_eq!(blobs.read(&shared).unwrap(), b"shared body");
    }

    /// The one-message entry points keep ingest's rule: `ingest_message` (a
    /// parsed message with its HTML part and attachments, no raw bytes) and
    /// `ingest_listed` (raw bytes) commit a row only after each blob it
    /// references is synced, by the process's own `fsync`, and renamed into
    /// place ([`crate::store::blobs::durability`]).
    #[test]
    fn a_single_message_row_commits_after_each_of_its_blobs_is_durable() {
        use crate::parse::AttachmentData;
        use crate::store::blobs::durability;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let att = |name: &str| AttachmentData {
            filename: name.into(),
            content: format!("the bytes of {name}").into_bytes(),
            content_id: None,
        };
        let mut parsed = email("parsed");
        parsed.message_id = Some("<parsed@example.com>".into());
        parsed.html_body = Some("<p>parsed body</p>".into());
        parsed.attachments = vec![att("a.pdf"), att("b.txt")];
        let mut listed = email("listed");
        listed.message_id = Some("<listed@example.com>".into());
        listed.body_text = "listed body".into();
        listed.attachments = vec![att("c.pdf")];
        let raw = b"Message-ID: <listed@example.com>\r\nSubject: listed\r\n\r\nlisted body\r\n";

        fn input<'a>(uid: i64, email: &'a FetchedEmail, raw: Option<&'a [u8]>) -> IngestInput<'a> {
            IngestInput {
                account: "acct",
                mailbox: "inbox",
                uid,
                email,
                raw,
            }
        }

        durability::watching_commits(&store, &log, || {
            ingest_message(&store, &blobs, &input(1, &parsed, None)).unwrap();
            ingest_listed(
                &store,
                &blobs,
                &input(2, &listed, Some(raw.as_slice())),
                &RebindPolicy::Always,
                None,
                &|_| false,
            )
            .unwrap();
        });

        let checked = durability::assert_rows_commit_after_their_blobs(&store, &log);
        let blobs_per_row: Vec<usize> = checked.iter().map(|(_, blobs)| *blobs).collect();
        // Body, HTML and two attachments; body, raw and one attachment.
        assert_eq!(blobs_per_row, vec![4, 3]);
    }

    /// A sync batch compiles no statement per message once its first
    /// messages have run each one: every statement of the per-message path,
    /// the transaction's own included, comes from the writer connection's
    /// cache, which holds them all. Both shapes a batch writes are measured,
    /// new rows (a root and its reply) and rows written again (the update
    /// branch, which releases the blobs the old version held).
    #[test]
    fn a_steady_sync_batch_compiles_no_statement_per_message() {
        use crate::parse::AttachmentData;
        use crate::store::counters;
        const N: i64 = 12;
        const WARM: usize = 2;
        counters::arm();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let listed: std::collections::HashSet<i64> = (1..=N).collect();
        // Odd messages root a thread, even ones answer the one before.
        let message = |n: i64, version: &str| -> (FetchedEmail, Vec<u8>) {
            let mid = format!("<m{n}@example.com>");
            let mut e = email(&format!("subject {n}"));
            e.message_id = Some(mid.clone());
            e.body_text = format!("body {n} {version}");
            e.attachments = vec![AttachmentData {
                filename: format!("a{n}.pdf"),
                content: format!("attachment {n} {version}").into_bytes(),
                content_id: None,
            }];
            let parent = match n % 2 {
                0 => format!(
                    "In-Reply-To: <m{0}@example.com>\r\nReferences: <m{0}@example.com>\r\n",
                    n - 1
                ),
                _ => String::new(),
            };
            let raw = format!(
                "Message-ID: {mid}\r\n{parent}Subject: subject {n}\r\n\r\nbody {n} {version}\r\n"
            );
            (e, raw.into_bytes())
        };

        let mut compiled = Vec::new();
        for version in ["new", "written again"] {
            let messages: Vec<_> = (1..=N).map(|n| message(n, version)).collect();
            let inputs: Vec<IngestInput<'_>> = messages
                .iter()
                .zip(1..)
                .map(|((email, raw), uid)| IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid,
                    email,
                    raw: Some(raw.as_slice()),
                })
                .collect();
            let mut prepared = Vec::new();
            for (staged, input) in stage_blobs(&blobs, &inputs).into_iter().zip(&inputs) {
                let (outcome, sql) = counters::recording(|| {
                    let outcome = ingest_listed_staged(
                        &store,
                        &blobs,
                        staged.unwrap(),
                        &RebindPolicy::UnlessListed(&listed),
                        None,
                        &|_| false,
                    )
                    .unwrap();
                    clear_ingest_failure(&store, input.account, input.mailbox, input.uid);
                    outcome
                });
                assert_eq!(outcome.inserted, version == "new");
                prepared.push(sql);
            }
            let steady: Vec<String> = prepared.drain(WARM..).flatten().collect();
            compiled.push((version, steady));
        }
        assert!(
            compiled.iter().all(|(_, steady)| steady.is_empty()),
            "statements compiled over the {} messages of each batch after its first {WARM}:\n{compiled:#?}",
            N as usize - WARM,
        );
    }

    /// The steady batches [`a_steady_sync_batch_compiles_no_statement_per_message`]
    /// does not reach compile nothing per message after their first messages
    /// either. Each is a Graph download, no bytes and a conversation id in its
    /// [`ThreadHints`]:
    ///
    /// - replies stored before their parents, each in a conversation of its
    ///   own (Exchange splits one when a subject changes): every message looks
    ///   up its conversation ([`thread_from_conversation`]) and every parent
    ///   gathers its reply (the reply `UPDATE` of [`gather_into_thread`]);
    /// - the same replies listed in a second folder, whose headers find their
    ///   parent while a copy of them is stored ([`MOVE_COPIES_SQL`]);
    /// - the inbox renumbered, its UIDs back on other messages, each of which
    ///   unbinds the row that held its UID (the squatter `UPDATE` of
    ///   [`ingest_in_tx`]).
    #[test]
    fn steady_graph_batches_compile_no_statement_per_message() {
        use crate::store::counters;
        const PAIRS: i64 = 6;
        const WARM: usize = 2;
        counters::arm();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let listed: std::collections::HashSet<i64> = (1..=2 * PAIRS).collect();

        // (mailbox, uid, Message-ID, In-Reply-To, conversation id)
        type Listed = (&'static str, i64, String, Option<String>, String);
        let reply = |k: i64| (format!("<r{k}@example.com>"), format!("<p{k}@example.com>"));
        let replies_first: Vec<Listed> = (1..=PAIRS)
            .flat_map(|k| {
                let (mid, parent) = reply(k);
                [
                    (
                        "inbox",
                        2 * k - 1,
                        mid,
                        Some(parent.clone()),
                        format!("rc{k}"),
                    ),
                    ("inbox", 2 * k, parent, None, format!("pc{k}")),
                ]
            })
            .collect();
        let copies: Vec<Listed> = (1..=PAIRS)
            .map(|k| {
                let (mid, parent) = reply(k);
                ("sent", k, mid, Some(parent), format!("rc{k}"))
            })
            .collect();
        let renumbered: Vec<Listed> = (1..=2 * PAIRS)
            .map(|n| {
                (
                    "inbox",
                    n,
                    format!("<s{n}@example.com>"),
                    None,
                    format!("sc{n}"),
                )
            })
            .collect();

        let mut compiled = Vec::new();
        for (batch, messages) in [
            ("replies before their parents", replies_first),
            ("copies in a second folder", copies),
            ("renumbered inbox", renumbered),
        ] {
            let emails: Vec<(FetchedEmail, ThreadHints)> = messages
                .iter()
                .map(|(_, _, mid, irt, conversation)| {
                    let mut e = email(&format!("subject {mid}"));
                    e.message_id = Some(mid.clone());
                    e.body_text = format!("body {mid}");
                    let hints = ThreadHints {
                        in_reply_to: irt.clone(),
                        references: irt.clone(),
                        conversation_id: Some(conversation.clone()),
                    };
                    (e, hints)
                })
                .collect();
            let inputs: Vec<IngestInput<'_>> = messages
                .iter()
                .zip(&emails)
                .map(|((mailbox, uid, ..), (email, _))| IngestInput {
                    account: "acct",
                    mailbox,
                    uid: *uid,
                    email,
                    raw: None,
                })
                .collect();
            let mut prepared = Vec::new();
            let staged = stage_blobs(&blobs, &inputs);
            for ((staged, input), (_, hints)) in staged.into_iter().zip(&inputs).zip(&emails) {
                let (outcome, sql) = counters::recording(|| {
                    let outcome = ingest_listed_staged(
                        &store,
                        &blobs,
                        staged.unwrap(),
                        &RebindPolicy::UnlessListed(&listed),
                        Some(hints),
                        &|_| false,
                    )
                    .unwrap();
                    clear_ingest_failure(&store, input.account, input.mailbox, input.uid);
                    outcome
                });
                assert!(
                    outcome.inserted,
                    "{batch}: {} is a new row",
                    outcome.message_id
                );
                prepared.push(sql);
            }
            let steady: Vec<String> = prepared.drain(WARM..).flatten().collect();
            compiled.push((batch, steady));
        }

        // The batches took the paths they are here for.
        let conn = store.conn();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM messages r JOIN messages p
                 ON p.message_id = r.in_reply_to AND p.thread_id = r.thread_id
                 WHERE r.message_id LIKE '<r%'"
            ),
            2 * PAIRS,
            "every reply, in both folders, sits in its parent's thread"
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM messages WHERE mailbox = 'inbox' AND uid < 0"),
            2 * PAIRS,
            "every row the renumbering displaced is unbound"
        );
        assert!(
            compiled.iter().all(|(_, steady)| steady.is_empty()),
            "statements compiled over each batch after its first {WARM} messages:\n{compiled:#?}",
        );
    }

    /// Stages hold at most the budget, a heavier item alone in its own, and
    /// cover every item in order.
    #[test]
    fn stage_ranges_keep_each_stage_within_the_budget() {
        assert_eq!(stage_ranges([], 10), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(stage_ranges([3, 3, 3, 3], 10), vec![0..3, 3..4]);
        assert_eq!(stage_ranges([0, 0, 0], 10), vec![0..3]);
        assert_eq!(
            stage_ranges([12, 1, 1, 30, 9, 1], 10),
            vec![0..1, 1..3, 3..4, 4..6]
        );
        assert_eq!(stage_ranges([10, 10], 10), vec![0..1, 1..2]);
    }

    /// PERSO-333 review: a failure counts towards the give-up only once
    /// [`FAILURE_SPACING_SECS`] has passed since the last one that counted,
    /// so a burst of passes (an IDLE tick per arrival) cannot use the budget
    /// up within a minute: a message is given up on only when it has failed
    /// for at least two spacings, an hour.
    #[test]
    fn failures_closer_than_the_spacing_count_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let age = |secs: i64| {
            store
                .conn()
                .execute("UPDATE ingest_failures SET updated = updated - ?1", [secs])
                .unwrap();
        };
        for _ in 0..5 {
            assert!(record_ingest_failure(&store, "acct", "inbox", 7, "refused"));
        }
        assert_eq!(ingest_failure_attempts(&store, "acct", "inbox", 7), 1);
        age(FAILURE_SPACING_SECS - 60);
        assert!(record_ingest_failure(&store, "acct", "inbox", 7, "refused"));
        assert_eq!(
            ingest_failure_attempts(&store, "acct", "inbox", 7),
            1,
            "still within the spacing of the first"
        );
        age(60);
        assert!(record_ingest_failure(&store, "acct", "inbox", 7, "refused"));
        assert_eq!(ingest_failure_attempts(&store, "acct", "inbox", 7), 2);
        age(FAILURE_SPACING_SECS);
        assert!(
            !record_ingest_failure(&store, "acct", "inbox", 7, "refused"),
            "the third, an hour after the first, gives up"
        );
        assert_eq!(ingest_failure_attempts(&store, "acct", "inbox", 7), 3);
        assert!(
            !record_ingest_failure(&store, "acct", "inbox", 7, "refused"),
            "and a given-up message stays given up on"
        );
    }

    /// PERSO-335: a store written before `ingest_failures.was_arrival` gains
    /// the column on its next open, with no rebuild: a failure row it held
    /// keeps its count and its error, and holds no answer.
    #[test]
    fn an_older_store_gains_the_arrival_column_and_keeps_its_failure_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        {
            let store = Store::open(&path).unwrap();
            store
                .conn()
                .execute_batch(
                    "ALTER TABLE ingest_failures DROP COLUMN was_arrival;
                     INSERT INTO ingest_failures (account, mailbox, uid, attempts, last_error, updated)
                     VALUES ('acct', 'inbox', 7, 2, 'refused', 1700000000);",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let kind: String = store
            .conn()
            .query_row(
                "SELECT type FROM pragma_table_info('ingest_failures') WHERE name = 'was_arrival'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kind, "INTEGER");
        let row: (i64, String, i64, Option<i64>) = store
            .conn()
            .query_row(
                "SELECT attempts, last_error, updated, was_arrival FROM ingest_failures
                 WHERE account = 'acct' AND mailbox = 'inbox' AND uid = 7",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, (2, "refused".to_string(), 1_700_000_000, None));
    }

    /// PERSO-335: whether a message was new mail is noted at its first
    /// failure and stands: a later answer does not replace it, the failure
    /// counted beside it is the first, and the write that clears the row is
    /// handed the answer, once. A message that was backlog, one with no
    /// answer and one that never failed are no late arrival.
    #[test]
    fn the_first_failures_answer_stands_and_is_handed_over_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let fail = |uid: i64, was_arrival: Option<bool>| {
            remember_failed_arrival(&store, "acct", "inbox", uid, was_arrival);
            record_ingest_failure(&store, "acct", "inbox", uid, "refused")
        };

        assert!(fail(7, Some(true)));
        assert_eq!(ingest_failure_attempts(&store, "acct", "inbox", 7), 1);
        assert!(fail(7, Some(false)), "a later pass sees it under the top");
        assert!(clear_ingest_failure(&store, "acct", "inbox", 7));
        assert!(
            !clear_ingest_failure(&store, "acct", "inbox", 7),
            "the answer went with the row"
        );

        assert!(fail(8, Some(false)));
        assert!(fail(8, Some(true)));
        assert!(!clear_ingest_failure(&store, "acct", "inbox", 8), "backlog");

        assert!(fail(9, None));
        assert!(fail(9, Some(true)));
        assert!(
            !clear_ingest_failure(&store, "acct", "inbox", 9),
            "no answer"
        );

        assert!(
            !clear_ingest_failure(&store, "acct", "inbox", 10),
            "never failed"
        );
        assert!(fail(7, Some(true)));
        assert!(
            !clear_ingest_failure(&store, "acct", "archive", 7),
            "another mailbox's UID 7"
        );
        assert!(clear_ingest_failure(&store, "acct", "inbox", 7));
    }

    /// PERSO-333 review: the give-up of a refusal says the server refused
    /// the message, in its words, and when mp asks again; not that the store
    /// failed to write it.
    #[test]
    fn a_refusal_given_up_on_says_so_in_the_servers_words_and_when_mp_asks_again() {
        let words = "the server answered NO: Some messages could not be FETCHed (Failure)";
        assert_eq!(
            refusal_give_up_words(3, "INBOX", words, "2026-11-21 10:00", true),
            "Giving up for now on UID 3 in 'INBOX': the server refused to send it on 3 passes \
             over at least 60 minutes (the server answered NO: Some messages could not be \
             FETCHed (Failure)). It no longer holds the prune back; mp asks the server for it \
             again after 2026-11-21 10:00, or at once on a full sync from the TUI or the \
             desktop app."
        );
        // A `status-only` folder's window caps a full sync too, so it is not
        // promised one.
        assert!(
            refusal_give_up_words(3, "Trash", words, "2026-11-21 10:00", false)
                .ends_with("mp asks the server for it again after 2026-11-21 10:00."),
        );
    }

    /// A row an older build stored with its `From` decoded, where a decoded
    /// `(` hides the mailbox, is stored again from its raw message, newest
    /// first and once; a row whose raw was evicted keeps what it holds, and a
    /// header with no encoded-word is never written again.
    #[test]
    fn the_address_backfill_stores_an_old_rows_addresses_again_once() {
        use crate::store::schema::{clear_meta, get_meta, META_ADDRESSES_REWRITTEN_BELOW};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let wire = "=?utf-8?q?=28?= <x@blocked.example> (=?utf-8?q?=29?=)";
        let raw = |uid: i64, from: &str| {
            format!(
                "From: {from}\r\nTo: me@x.com\r\nSubject: s{uid}\r\nMessage-ID: <m{uid}@x>\r\n\r\nbody\r\n"
            )
        };
        let ingest = |uid: i64, from: &str| -> i64 {
            let raw = raw(uid, from);
            let email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
            ingest_message(
                &store,
                &blobs,
                &IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid,
                    email: &email,
                    raw: Some(raw.as_bytes()),
                },
            )
            .unwrap()
            .row_id
        };
        let from_of = |row: i64| -> String {
            store
                .conn()
                .query_row("SELECT from_ FROM messages WHERE id = ?1", [row], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        let old = ingest(1, wire);
        let evicted = ingest(2, wire);
        let fresh = ingest(3, "Jane <jane@x.com>");
        assert_eq!(from_of(old), r#""(" <x@blocked.example>"#);
        assert_eq!(
            get_meta(store.conn(), META_ADDRESSES_REWRITTEN_BELOW)
                .unwrap()
                .as_deref(),
            Some("0"),
            "a store this build made owes nothing"
        );
        assert_eq!(
            rewrite_stored_addresses(&store, &blobs, 2).unwrap().len(),
            0
        );

        // As an older build left them: decoded, and no cursor in `meta`.
        for row in [old, evicted] {
            store
                .conn()
                .execute(
                    "UPDATE messages SET from_ = '( <x@blocked.example> ())' WHERE id = ?1",
                    [row],
                )
                .unwrap();
        }
        // A header with no encoded-word is never written again, whatever the
        // row holds for it.
        let set = |column: &str, row: i64, value: &str| {
            store
                .conn()
                .execute(
                    &format!("UPDATE messages SET {column} = ?2 WHERE id = ?1"),
                    rusqlite::params![row, value],
                )
                .unwrap();
        };
        set("from_", fresh, r#""Jane" <jane@x.com>"#);
        set("to_", old, "Me <me@x.com>");
        clear_meta(store.conn(), META_ADDRESSES_REWRITTEN_BELOW).unwrap();
        std::fs::remove_file(blobs.path_for(&BlobHash::of(raw(2, wire).as_bytes()))).unwrap();

        // Newest first: the fresh row is as stored, the evicted one is left.
        assert_eq!(
            rewrite_stored_addresses(&store, &blobs, 2).unwrap().len(),
            0
        );
        assert_eq!(from_of(fresh), r#""Jane" <jane@x.com>"#);
        assert_eq!(from_of(evicted), "( <x@blocked.example> ())");
        assert_eq!(from_of(old), "( <x@blocked.example> ())");
        assert_eq!(
            rewrite_stored_addresses(&store, &blobs, 2).unwrap().len(),
            1
        );
        assert_eq!(from_of(old), r#""(" <x@blocked.example>"#);
        let to_of_old: String = store
            .conn()
            .query_row("SELECT to_ FROM messages WHERE id = ?1", [old], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(to_of_old, "Me <me@x.com>");
        assert_eq!(
            crate::parse::extract_email_address(&from_of(old)),
            "x@blocked.example"
        );
        // Through: nothing more is read.
        assert_eq!(
            get_meta(store.conn(), META_ADDRESSES_REWRITTEN_BELOW)
                .unwrap()
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            rewrite_stored_addresses(&store, &blobs, 2).unwrap().len(),
            0
        );
    }

    #[test]
    fn a_present_header_wins_over_synthesis() {
        let mut e = email("hello");
        e.message_id = Some("  <real@example.com>  ".into());
        assert_eq!(resolve_message_id(&e, None), "<real@example.com>");
        e.message_id = Some("   ".into());
        assert!(resolve_message_id(&e, None).ends_with("@local.invalid>"));
    }

    #[test]
    fn graph_uids_are_stable_and_positive() {
        assert_eq!(graph_uid("AAMkAGI2"), graph_uid("AAMkAGI2"));
        assert_ne!(graph_uid("AAMkAGI2"), graph_uid("AAMkAGI3"));
        assert!(graph_uid("AAMkAGI2") >= 0);
    }

    #[test]
    fn message_ids_split_out_of_a_references_header() {
        assert_eq!(
            split_message_ids("<a@x> <b@x>\r\n <c@x>"),
            vec!["<a@x>", "<b@x>", "<c@x>"]
        );
        assert!(split_message_ids("garbage").is_empty());
    }

    /// The window the Graph prune leaves alone (#0065). Symmetric, so a
    /// sender's fast clock is covered, and bounded, so nothing is immortal.
    #[test]
    fn a_freshly_dated_row_is_held_back_from_the_prune() {
        let now = 1_800_000_000;
        assert!(too_fresh_to_prune(now, now), "a message dated this instant");
        assert!(too_fresh_to_prune(now - PRUNE_MIN_AGE_SECS + 1, now));
        assert!(!too_fresh_to_prune(now - PRUNE_MIN_AGE_SECS, now));
        assert!(!too_fresh_to_prune(now - 86_400, now));
        // Clock skew in both directions, and the absurd date that must not buy
        // a row permanent residence.
        assert!(too_fresh_to_prune(now + 60, now));
        assert!(!too_fresh_to_prune(now + 10 * 365 * 86_400, now));
        // An unparseable `Date:` stores 0, which is prunable like any old row.
        assert!(!too_fresh_to_prune(0, now));
    }

    /// A listing binds each Graph row of its folder to the item it lists
    /// under the row's Message-ID (PERSO-245), a row a local move parked on
    /// its sentinel included; a row of another folder is not touched, and an
    /// id already bound is not written again.
    #[test]
    fn a_listing_binds_its_rows_to_their_graph_items() {
        let fx = crate::reconcile::tests::fixture();
        let held = fx.ingest_plain("inbox", graph_uid("<held@x>"), "Held");
        let moved = fx.ingest_plain("inbox", 7, "Moved");
        let elsewhere = fx.ingest_plain("archive", 8, "Elsewhere");
        let conn = fx.store.conn();
        conn.execute(
            "UPDATE messages SET message_id = '<held@x>' WHERE id = ?1",
            [held],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET message_id = '<moved@x>', uid = -id WHERE id = ?1",
            [moved],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET message_id = '<held@x>' WHERE id = ?1",
            [elsewhere],
        )
        .unwrap();
        let graph_id = |id: i64| -> Option<String> {
            conn.query_row("SELECT graph_id FROM messages WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
        };

        let listing = [("<held@x>", "AAMk-held"), ("<moved@x>", "AAMk-moved")];
        assert_eq!(bind_graph_ids(&fx.store, "alice", "inbox", listing), 2);
        assert_eq!(graph_id(held).as_deref(), Some("AAMk-held"));
        assert_eq!(graph_id(moved).as_deref(), Some("AAMk-moved"));
        assert_eq!(graph_id(elsewhere), None);
        assert_eq!(bind_graph_ids(&fx.store, "alice", "inbox", listing), 0);

        // Another client moved it out and back: the item has a new id.
        let listing = [("<held@x>", "AAMk-back")];
        assert_eq!(bind_graph_ids(&fx.store, "alice", "inbox", listing), 1);
        assert_eq!(graph_id(held).as_deref(), Some("AAMk-back"));
    }

    mod attachment_repair {
        use super::*;
        use crate::parse::AttachmentData;
        use tempfile::TempDir;

        struct Fixture {
            _dir: TempDir,
            store: Store,
            blobs: BlobStore,
        }

        fn fixture() -> Fixture {
            let dir = TempDir::new().unwrap();
            let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
            let blobs = BlobStore::new(dir.path().join("blobs"));
            Fixture {
                _dir: dir,
                store,
                blobs,
            }
        }

        fn att(filename: &str, content: &[u8]) -> AttachmentData {
            AttachmentData {
                filename: filename.into(),
                content: content.to_vec(),
                content_id: None,
            }
        }

        /// Ingest one Graph-shaped message the way the sync does: `has` is the
        /// server's `hasAttachments`, `attachments` what the fetch brought.
        fn ingest(
            fx: &Fixture,
            mailbox: &str,
            subject: &str,
            date: &str,
            has: bool,
            attachments: Vec<AttachmentData>,
        ) -> (i64, i64) {
            let mut e = email(subject);
            e.date = date.into();
            e.message_id = Some(format!("<{subject}@example.com>"));
            e.has_attachments = has;
            e.attachments = attachments;
            let uid = graph_uid(&resolve_message_id(&e, None));
            let row = ingest_message(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox,
                    uid,
                    email: &e,
                    raw: None,
                },
            )
            .unwrap()
            .row_id;
            (row, uid)
        }

        fn candidate_rows(fx: &Fixture, mailbox: &str, now: i64, limit: usize) -> Vec<i64> {
            attachment_repair_candidates(&fx.store, "acct", mailbox, now, limit)
                .unwrap()
                .into_iter()
                .map(|c| c.row_id)
                .collect()
        }

        const OLD: &str = "Mon, 01 Jan 2024 12:00:00 +0000";
        const NEW: &str = "Tue, 02 Jan 2024 12:00:00 +0000";

        /// Only a message the server marked as having attachments and the
        /// store holds none for is owed a repair, newest first, within the
        /// mailbox asked about and the bound.
        #[test]
        fn only_messages_missing_their_attachments_are_candidates() {
            let fx = fixture();
            let (old_gap, _) = ingest(&fx, "inbox", "old-gap", OLD, true, vec![]);
            let (new_gap, _) = ingest(&fx, "inbox", "new-gap", NEW, true, vec![]);
            ingest(&fx, "inbox", "plain", NEW, false, vec![]);
            ingest(
                &fx,
                "inbox",
                "whole",
                NEW,
                true,
                vec![att("a.pdf", b"%PDF")],
            );
            ingest(&fx, "archive", "elsewhere", NEW, true, vec![]);

            assert_eq!(candidate_rows(&fx, "inbox", 0, 10), vec![new_gap, old_gap]);
            assert_eq!(candidate_rows(&fx, "inbox", 0, 1), vec![new_gap]);
        }

        /// The repair writes only attachment references, in ingest's order
        /// (sidecar first), takes a blob reference for each, and leaves the
        /// message out of every later pass.
        #[test]
        fn a_repair_attaches_the_blobs_and_ends_the_candidacy() {
            let fx = fixture();
            let (row, _) = ingest(&fx, "inbox", "gap", OLD, true, vec![]);
            let size_before: i64 = fx
                .store
                .conn()
                .query_row("SELECT size FROM messages WHERE id = ?1", [row], |r| {
                    r.get(0)
                })
                .unwrap();
            note_attachment_repair_failure(&fx.store, row, "HTTP 503", 0).unwrap();

            let written = attach_missing_attachments(
                &fx.store,
                &fx.blobs,
                row,
                Some(b"BEGIN:VCALENDAR"),
                &[att("a.pdf", b"%PDF"), att("b.txt", b"hello")],
            )
            .unwrap();
            assert_eq!(written, 3);

            let refs: Vec<(i64, String)> = fx
                .store
                .conn()
                .prepare(
                    "SELECT ordinal, filename FROM message_blobs
                     WHERE message_row = ?1 AND kind = 'attachment' ORDER BY ordinal",
                )
                .unwrap()
                .query_map([row], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert_eq!(
                refs,
                vec![
                    (0, crate::parse::CALENDAR_SIDECAR_NAME.to_string()),
                    (1, "a.pdf".to_string()),
                    (2, "b.txt".to_string())
                ]
            );
            // The reader sees the two files; the sidecar is the invite.
            assert_eq!(
                crate::store::read::attachments_for(&fx.store, row)
                    .unwrap()
                    .len(),
                2
            );
            let hash = fx.blobs.write(b"%PDF").unwrap();
            assert_eq!(
                crate::store::blobs::refcount(fx.store.conn(), &hash).unwrap(),
                1
            );
            let size_after: i64 = fx
                .store
                .conn()
                .query_row("SELECT size FROM messages WHERE id = ?1", [row], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(size_after, size_before + 15 + 4 + 5);
            let state: i64 = fx
                .store
                .conn()
                .query_row("SELECT COUNT(*) FROM attachment_repairs", [], |r| r.get(0))
                .unwrap();
            assert_eq!(state, 0, "a repaired message keeps no repair state");
            assert!(candidate_rows(&fx, "inbox", i64::MAX, 10).is_empty());

            // A second repair of the same row writes nothing twice.
            let again =
                attach_missing_attachments(&fx.store, &fx.blobs, row, None, &[att("c", b"x")])
                    .unwrap();
            assert_eq!(again, 0);
            assert_eq!(
                crate::store::read::attachments_for(&fx.store, row)
                    .unwrap()
                    .len(),
                2
            );
        }

        /// A repair records the row it repaired as an update, for the
        /// daemon's `list.patch` (D3i): its paperclip and size changed. A
        /// repair that writes nothing records nothing.
        #[test]
        fn a_repair_records_the_row_it_repairs_once() {
            let fx = fixture();
            let (row, _) = ingest(&fx, "inbox", "inline-only", OLD, false, vec![]);
            let (_listener, heard) = super::listen(fx._dir.path());

            let written = attach_missing_attachments(
                &fx.store,
                &fx.blobs,
                row,
                None,
                &[att("a.pdf", b"%PDF")],
            )
            .unwrap();
            assert_eq!(written, 1);
            assert_eq!(
                *heard.lock().unwrap(),
                vec![super::updated(&fx.store, row, "inbox")]
            );

            let again =
                attach_missing_attachments(&fx.store, &fx.blobs, row, None, &[att("b", b"x")])
                    .unwrap();
            assert_eq!(again, 0);
            assert_eq!(
                heard.lock().unwrap().len(),
                1,
                "a no-op repair records nothing"
            );
        }

        /// A message whose attachments the server cannot hand over is asked
        /// about once and never again.
        #[test]
        fn a_settled_message_is_never_a_candidate_again() {
            let fx = fixture();
            let (row, _) = ingest(&fx, "inbox", "item-only", OLD, true, vec![]);
            settle_attachment_repair(&fx.store, row).unwrap();
            assert!(candidate_rows(&fx, "inbox", i64::MAX, 10).is_empty());
        }

        /// A failed repair waits out a doubling backoff, capped at a day, and
        /// comes back once it is due: never every tick, never given up on.
        #[test]
        fn a_failed_repair_backs_off_and_comes_back() {
            let fx = fixture();
            let (row, _) = ingest(&fx, "inbox", "flaky", OLD, true, vec![]);
            let now = 1_800_000_000;

            assert_eq!(
                note_attachment_repair_failure(&fx.store, row, "e", now).unwrap(),
                1
            );
            assert!(candidate_rows(&fx, "inbox", now + 60, 10).is_empty());
            assert_eq!(
                candidate_rows(&fx, "inbox", now + ATTACHMENT_REPAIR_BASE_BACKOFF_SECS, 10),
                vec![row]
            );

            assert_eq!(
                note_attachment_repair_failure(&fx.store, row, "e", now).unwrap(),
                2
            );
            assert!(
                candidate_rows(&fx, "inbox", now + ATTACHMENT_REPAIR_BASE_BACKOFF_SECS, 10)
                    .is_empty()
            );
            assert_eq!(
                candidate_rows(
                    &fx,
                    "inbox",
                    now + 2 * ATTACHMENT_REPAIR_BASE_BACKOFF_SECS,
                    10
                ),
                vec![row]
            );

            assert_eq!(attachment_repair_backoff_secs(1), 3600);
            assert_eq!(attachment_repair_backoff_secs(3), 4 * 3600);
            assert_eq!(
                attachment_repair_backoff_secs(6),
                ATTACHMENT_REPAIR_MAX_BACKOFF_SECS
            );
            assert_eq!(
                attachment_repair_backoff_secs(i64::MAX),
                ATTACHMENT_REPAIR_MAX_BACKOFF_SECS
            );
        }

        /// The repair state is scoped by the message row, so a prune takes it
        /// along rather than leaving it to a later row on the same id.
        #[test]
        fn a_pruned_message_takes_its_repair_state_along() {
            let fx = fixture();
            let (row, uid) = ingest(&fx, "inbox", "gone", OLD, true, vec![]);
            settle_attachment_repair(&fx.store, row).unwrap();
            assert_eq!(
                prune_vanished(&fx.store, &fx.blobs, "acct", "inbox", &[uid]),
                1
            );
            let state: i64 = fx
                .store
                .conn()
                .query_row("SELECT COUNT(*) FROM attachment_repairs", [], |r| r.get(0))
                .unwrap();
            assert_eq!(state, 0);
        }

        /// A store written by a build that predates the table gains it on its
        /// next open, with no rebuild.
        #[test]
        fn an_older_store_gains_the_repair_table_on_open() {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("store.sqlite3");
            {
                let store = Store::open(&path).unwrap();
                store
                    .conn()
                    .execute_batch("DROP TABLE attachment_repairs")
                    .unwrap();
            }
            let store = Store::open(&path).unwrap();
            assert!(attachment_repair_candidates(&store, "acct", "inbox", 0, 10)
                .unwrap()
                .is_empty());
        }
    }

    /// PERSO-165: the inline mark ingest records on an attachment reference,
    /// what the readers make of it, and the backfill of the rows an older
    /// build stored without it.
    mod inline {
        use super::*;
        use crate::parse::AttachmentData;
        use crate::store::read;
        use tempfile::TempDir;

        struct Fixture {
            dir: TempDir,
            store: Store,
            blobs: BlobStore,
        }

        fn fixture() -> Fixture {
            let dir = TempDir::new().unwrap();
            let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
            let blobs = BlobStore::new(dir.path().join("blobs"));
            Fixture { dir, store, blobs }
        }

        /// The leading bytes of a PNG, which is all the image test reads.
        const LOGO: &[u8] = b"\x89PNG\r\n\x1a\nlogo";
        const PDF: &[u8] = b"%PDF-1.7 report";
        const HTML: &str = "<p>See attached.</p><img src=\"CID:image001.png@01DA.0000\">\
                            <a href=\"cid:doc@x\">doc</a>";

        /// An Outlook-shaped IMAP message: a related HTML body with its logo,
        /// a real PDF that carries a Content-ID too (Exchange gives every part
        /// one), and a PDF the HTML links by `cid:`.
        fn outlook_raw() -> String {
            use base64::Engine as _;
            let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
            format!(
                "From: Alice <alice@example.com>\r\nTo: me@example.com\r\n\
Subject: Signed\r\nMessage-ID: <signed@example.com>\r\n\
Date: Mon, 01 Jan 2024 12:00:00 +0000\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"MIX\"\r\n\r\n\
--MIX\r\nContent-Type: multipart/related; boundary=\"REL\"\r\n\r\n\
--REL\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{HTML}\r\n\
--REL\r\nContent-Type: image/png; name=\"image001.png\"\r\n\
Content-ID: <image001.png@01DA.0000>\r\n\
Content-Transfer-Encoding: base64\r\n\r\n{logo}\r\n\
--REL--\r\n\
--MIX\r\nContent-Type: application/pdf; name=\"report.pdf\"\r\n\
Content-ID: <abc@outlook.com>\r\n\
Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\n{pdf}\r\n\
--MIX\r\nContent-Type: application/pdf; name=\"doc.pdf\"\r\n\
Content-ID: <doc@x>\r\n\
Content-Disposition: attachment; filename=\"doc.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\n{pdf}\r\n\
--MIX--\r\n",
                logo = b64(LOGO),
                pdf = b64(PDF),
            )
        }

        fn ingest_imap(fx: &Fixture, uid: i64) -> i64 {
            let raw = outlook_raw();
            let email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
            ingest_message(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid,
                    email: &email,
                    raw: Some(raw.as_bytes()),
                },
            )
            .unwrap()
            .row_id
        }

        fn att(filename: &str, content: &[u8], cid: &str) -> AttachmentData {
            AttachmentData {
                filename: filename.into(),
                content: content.to_vec(),
                content_id: Some(cid.into()),
            }
        }

        /// The same message as Graph hands it over: no raw, the HTML body,
        /// and the file attachments with their `contentId`. Graph's own
        /// `hasAttachments` is what it says for these files: true when one
        /// of them is not an image the HTML references.
        fn graph_email(subject: &str, attachments: Vec<AttachmentData>) -> FetchedEmail {
            let mut e = email(subject);
            e.message_id = Some(format!("<{subject}@example.com>"));
            e.html_body = Some(HTML.to_string());
            e.has_attachments = true;
            e.server_has_attachments =
                Some(attachments.iter().any(|a| !a.filename.ends_with(".png")));
            e.attachments = attachments;
            e
        }

        fn ingest_graph(fx: &Fixture, e: &FetchedEmail) -> i64 {
            ingest_message(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid: graph_uid(&resolve_message_id(e, None)),
                    email: e,
                    raw: None,
                },
            )
            .unwrap()
            .row_id
        }

        fn outlook_graph_attachments() -> Vec<AttachmentData> {
            vec![
                att("image001.png", LOGO, "image001.png@01DA.0000"),
                att("report.pdf", PDF, "abc@outlook.com"),
                att("doc.pdf", PDF, "doc@x"),
            ]
        }

        /// `(filename, content_id, is_inline)` of every attachment reference.
        fn marks(fx: &Fixture, row: i64) -> Vec<(String, Option<String>, Option<bool>)> {
            fx.store
                .conn()
                .prepare(
                    "SELECT filename, content_id, is_inline FROM message_blobs
                     WHERE message_row = ?1 AND kind = 'attachment' ORDER BY ordinal",
                )
                .unwrap()
                .query_map([row], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get::<_, Option<i64>>(2)?.map(|v| v != 0),
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }

        fn expected_marks() -> Vec<(String, Option<String>, Option<bool>)> {
            vec![
                (
                    "image001.png".into(),
                    Some("image001.png@01da.0000".into()),
                    Some(true),
                ),
                (
                    "report.pdf".into(),
                    Some("abc@outlook.com".into()),
                    Some(false),
                ),
                ("doc.pdf".into(), Some("doc@x".into()), Some(false)),
            ]
        }

        /// The names the readers list as real attachments, the inline
        /// images left for their own group.
        fn listed(fx: &Fixture, row: i64) -> Vec<String> {
            read::attachments_for(&fx.store, row)
                .unwrap()
                .into_iter()
                .filter(|a| !a.inline)
                .map(|a| a.name)
                .collect()
        }

        fn has_attachments(fx: &Fixture, row: i64) -> bool {
            fx.store
                .conn()
                .query_row(
                    "SELECT has_attachments FROM messages WHERE id = ?1",
                    [row],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
                != 0
        }

        /// Forget the marks, as a row an older build stored has none.
        fn unmark(fx: &Fixture, row: i64) {
            fx.store
                .conn()
                .execute(
                    "UPDATE message_blobs SET content_id = NULL, is_inline = NULL
                     WHERE message_row = ?1",
                    [row],
                )
                .unwrap();
        }

        /// IMAP: the logo is marked inline with its id, both PDFs are not
        /// (one carries an id the HTML never names, the other is a document
        /// the HTML links), and the listings leave the logo out.
        #[test]
        fn imap_ingest_marks_the_referenced_image_inline() {
            let fx = fixture();
            let row = ingest_imap(&fx, 1);
            assert_eq!(marks(&fx, row), expected_marks());
            assert_eq!(listed(&fx, row), vec!["report.pdf", "doc.pdf"]);
            assert!(has_attachments(&fx, row));
        }

        /// Graph: the same marks from `contentId` and the stored HTML.
        #[test]
        fn graph_ingest_marks_the_referenced_image_inline() {
            let fx = fixture();
            let row = ingest_graph(&fx, &graph_email("g", outlook_graph_attachments()));
            assert_eq!(marks(&fx, row), expected_marks());
            assert_eq!(listed(&fx, row), vec!["report.pdf", "doc.pdf"]);
            assert!(has_attachments(&fx, row));
        }

        /// The full listing keeps the inline image, flagged, in stored
        /// order: it stays reachable for saving, opening and hooks.
        #[test]
        fn attachments_for_lists_the_inline_images_with_their_flag() {
            let fx = fixture();
            for row in [
                ingest_imap(&fx, 1),
                ingest_graph(&fx, &graph_email("g", outlook_graph_attachments())),
            ] {
                let all: Vec<(String, bool)> = read::attachments_for(&fx.store, row)
                    .unwrap()
                    .into_iter()
                    .map(|a| (a.name, a.inline))
                    .collect();
                assert_eq!(
                    all,
                    vec![
                        ("image001.png".to_string(), true),
                        ("report.pdf".to_string(), false),
                        ("doc.pdf".to_string(), false),
                    ]
                );
            }
        }

        /// A Graph message whose real attachment is an attached Outlook item
        /// or a cloud link (never stored) beside an inline logo keeps its
        /// paperclip: Graph's `hasAttachments` is false for an inline-only
        /// message, so a true one names a real attachment.
        #[test]
        fn a_graph_item_attachment_beside_an_inline_logo_keeps_the_paperclip() {
            let fx = fixture();
            let mut e = graph_email(
                "item",
                vec![att("image001.png", LOGO, "image001.png@01DA.0000")],
            );
            e.server_has_attachments = Some(true);
            let row = ingest_graph(&fx, &e);
            assert!(
                listed(&fx, row).is_empty(),
                "the logo is no real attachment"
            );
            assert!(has_attachments(&fx, row));
        }

        /// The same message stored by an older build: the metadata backfill
        /// sees the item attachment in the listing and keeps the paperclip.
        #[test]
        fn the_metadata_backfill_counts_an_item_attachment_for_the_paperclip() {
            let fx = fixture();
            let e = graph_email(
                "item-old",
                vec![att("image001.png", LOGO, "image001.png@01DA.0000")],
            );
            let row = ingest_graph(&fx, &e);
            unmark(&fx, row);
            let listing = vec![
                ServerAttachment {
                    name: "image001.png".into(),
                    content_id: Some("image001.png@01DA.0000".into()),
                    is_file: true,
                },
                ServerAttachment {
                    name: "Forwarded message".into(),
                    content_id: None,
                    is_file: false,
                },
            ];
            apply_inline_metadata(&fx.store, &fx.blobs, row, Some(&listing)).unwrap();
            assert_eq!(
                marks(&fx, row),
                vec![(
                    "image001.png".into(),
                    Some("image001.png@01da.0000".into()),
                    Some(true)
                )]
            );
            assert!(has_attachments(&fx, row));

            let logo_only = ingest_graph(
                &fx,
                &graph_email(
                    "logo-old",
                    vec![att("image001.png", LOGO, "image001.png@01DA.0000")],
                ),
            );
            unmark(&fx, logo_only);
            apply_inline_metadata(&fx.store, &fx.blobs, logo_only, Some(&listing[..1])).unwrap();
            assert!(!has_attachments(&fx, logo_only));
        }

        /// The `part` index a client addresses an attachment by is its
        /// position in the full listing, so it is the same before and after
        /// the backfill classifies the row.
        #[test]
        fn the_part_indexes_survive_the_classification() {
            let fx = fixture();
            let row = ingest_imap(&fx, 5);
            unmark(&fx, row);
            let parts = |fx: &Fixture| -> Vec<(String, String)> {
                read::attachments_for(&fx.store, row)
                    .unwrap()
                    .into_iter()
                    .map(|a| (a.name, a.hash))
                    .collect()
            };
            let before = parts(&fx);
            assert!(read::attachments_for(&fx.store, row)
                .unwrap()
                .iter()
                .all(|a| !a.inline));
            classify_inline_from_raw(&fx.store, &fx.blobs, "acct", 10).unwrap();
            assert_eq!(parts(&fx), before);
            assert!(read::attachments_for(&fx.store, row).unwrap()[0].inline);
        }

        /// A message whose only parts are inline images has no attachment.
        #[test]
        fn an_inline_only_message_has_no_attachments() {
            let fx = fixture();
            let e = graph_email(
                "logo-only",
                vec![att("image001.png", LOGO, "<image001.png@01DA.0000>")],
            );
            let row = ingest_graph(&fx, &e);
            assert!(listed(&fx, row).is_empty());
            assert!(!has_attachments(&fx, row));
            assert!(
                attachment_repair_candidates(&fx.store, "acct", "inbox", 0, 10)
                    .unwrap()
                    .is_empty(),
                "stored inline parts settle the server's claim"
            );
        }

        /// The forward of a Graph row carries the real attachments only.
        #[test]
        fn a_graph_forward_keeps_the_real_attachments_only() {
            let fx = fixture();
            let row = ingest_graph(&fx, &graph_email("fwd", outlook_graph_attachments()));
            let dest = fx.dir.path().join("fwd");
            let written =
                read::materialise_forward_attachments(&fx.store, &fx.blobs, row, &dest).unwrap();
            let names: Vec<_> = written
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            assert_eq!(names, vec!["report.pdf", "doc.pdf"]);
        }

        /// A Graph row's inline images come out of its blobs by content id,
        /// and an unmarked row asks for the raw fallback.
        #[test]
        fn a_graph_row_serves_its_inline_images_from_the_blobs() {
            let fx = fixture();
            let row = ingest_graph(&fx, &graph_email("render", outlook_graph_attachments()));
            let references = read::inline_references(&fx.store, row)
                .unwrap()
                .expect("a marked row answers from its blobs");
            let (images, hashes, readable) = read::inline_images_of(&fx.blobs, row, &references);
            assert!(readable);
            assert_eq!(images.len(), 1);
            assert_eq!(images[0].content_id, "image001.png@01da.0000");
            assert_eq!(images[0].media_type, "image/png");
            assert_eq!(images[0].content, LOGO);
            assert_eq!(hashes.len(), 1);
            let page = crate::parse::embed_inline_images(HTML, &images);
            assert!(page.contains("src=\"data:image/png;base64,"), "{page}");
            assert!(
                page.contains("cid:doc@x"),
                "the document link stays: {page}"
            );

            unmark(&fx, row);
            assert!(read::inline_references(&fx.store, row).unwrap().is_none());
        }

        /// The raw backfill restores ingest's marks on a row an older build
        /// stored, recomputes its flag, and is a no-op once done.
        #[test]
        fn the_raw_backfill_marks_an_old_row_once() {
            let fx = fixture();
            let row = ingest_imap(&fx, 7);
            unmark(&fx, row);
            assert_eq!(
                listed(&fx, row).len(),
                3,
                "an unmarked row lists every part"
            );

            assert_eq!(
                classify_inline_from_raw(&fx.store, &fx.blobs, "acct", 10)
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(marks(&fx, row), expected_marks());
            assert_eq!(listed(&fx, row), vec!["report.pdf", "doc.pdf"]);
            assert_eq!(
                classify_inline_from_raw(&fx.store, &fx.blobs, "acct", 10)
                    .unwrap()
                    .len(),
                0
            );
        }

        /// An old inline-only row with its raw message loses its paperclip.
        #[test]
        fn the_raw_backfill_recomputes_the_attachment_flag() {
            let fx = fixture();
            let raw = outlook_raw();
            let mut email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
            email.attachments.truncate(1);
            let row = ingest_message(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid: 3,
                    email: &email,
                    raw: Some(raw.as_bytes()),
                },
            )
            .unwrap()
            .row_id;
            unmark(&fx, row);
            fx.store
                .conn()
                .execute("UPDATE messages SET has_attachments = 1", [])
                .unwrap();
            classify_inline_from_raw(&fx.store, &fx.blobs, "acct", 10).unwrap();
            assert!(!has_attachments(&fx, row));
        }

        /// The Graph metadata backfill pairs the server's listing with the
        /// stored references by name and order, marks them as ingest would,
        /// and leaves the candidate set; a second look changes nothing.
        #[test]
        fn the_metadata_backfill_marks_an_old_graph_row_once() {
            let fx = fixture();
            let row = ingest_graph(&fx, &graph_email("old", outlook_graph_attachments()));
            unmark(&fx, row);
            let candidates = inline_lookup_candidates(&fx.store, "acct", "inbox", 10).unwrap();
            assert_eq!(
                candidates.iter().map(|c| c.row_id).collect::<Vec<_>>(),
                vec![row]
            );
            let server = |name: &str, cid: &str| ServerAttachment {
                name: name.into(),
                content_id: Some(cid.into()),
                is_file: true,
            };
            let listing = vec![
                server("image001.png", "<image001.png@01DA.0000>"),
                // A zero-byte placeholder ingest never stored.
                server("empty.txt", "e@x"),
                server("report.pdf", "abc@outlook.com"),
                server("doc.pdf", "doc@x"),
            ];
            apply_inline_metadata(&fx.store, &fx.blobs, row, Some(&listing)).unwrap();
            assert_eq!(marks(&fx, row), expected_marks());
            assert!(inline_lookup_candidates(&fx.store, "acct", "inbox", 10)
                .unwrap()
                .is_empty());

            apply_inline_metadata(&fx.store, &fx.blobs, row, Some(&[])).unwrap();
            assert_eq!(
                marks(&fx, row),
                expected_marks(),
                "a mark is never rewritten"
            );
        }

        /// A backfill that takes the paperclip off an older build's row
        /// records the row as an update, for the daemon's `list.patch`
        /// (D3i); one that leaves the paperclip as it was records nothing.
        #[test]
        fn the_metadata_backfill_records_the_paperclip_it_changes() {
            let fx = fixture();
            let server = vec![ServerAttachment {
                name: "image001.png".into(),
                content_id: Some("image001.png@01DA.0000".into()),
                is_file: true,
            }];
            let logo = || vec![att("image001.png", LOGO, "image001.png@01DA.0000")];
            let logo_only = ingest_graph(&fx, &graph_email("logo-old", logo()));
            unmark(&fx, logo_only);
            // An older build listed the inline logo as an attachment.
            fx.store
                .conn()
                .execute(
                    "UPDATE messages SET has_attachments = 1 WHERE id = ?1",
                    [logo_only],
                )
                .unwrap();
            let unchanged = ingest_graph(&fx, &graph_email("pdf-old", outlook_graph_attachments()));
            unmark(&fx, unchanged);
            let (_listener, heard) = super::listen(fx.dir.path());

            apply_inline_metadata(&fx.store, &fx.blobs, logo_only, Some(&server)).unwrap();
            assert!(!has_attachments(&fx, logo_only));
            assert_eq!(
                *heard.lock().unwrap(),
                vec![super::updated(&fx.store, logo_only, "inbox")]
            );

            assert!(has_attachments(&fx, unchanged));
            apply_inline_metadata(&fx.store, &fx.blobs, unchanged, None).unwrap();
            assert!(has_attachments(&fx, unchanged));
            assert_eq!(
                heard.lock().unwrap().len(),
                1,
                "an unchanged paperclip records nothing"
            );
        }

        /// A row the server no longer lists is marked from what the store
        /// holds: every reference listed, as before, and out of the set.
        #[test]
        fn the_metadata_backfill_settles_a_row_the_server_lost() {
            let fx = fixture();
            let row = ingest_graph(&fx, &graph_email("lost", outlook_graph_attachments()));
            unmark(&fx, row);
            apply_inline_metadata(&fx.store, &fx.blobs, row, None).unwrap();
            assert_eq!(listed(&fx, row).len(), 3);
            assert!(inline_lookup_candidates(&fx.store, "acct", "inbox", 10)
                .unwrap()
                .is_empty());
        }

        /// An inline-only Graph row stored before 88342da1, with no
        /// attachment at all, is queued once for the attachment repair, which
        /// then stores its logo inline and leaves it without a paperclip.
        #[test]
        fn an_old_inline_only_row_is_queued_for_the_repair_once() {
            let fx = fixture();
            let mut e = graph_email("bare", vec![]);
            e.has_attachments = false;
            let row = ingest_graph(&fx, &e);
            ingest_graph(&fx, &email("no-html"));
            assert_eq!(
                mark_inline_only_rows(&fx.store, &fx.blobs, "acct").unwrap(),
                0,
                "a store this build created is stamped at birth"
            );
            crate::store::schema::clear_meta(
                fx.store.conn(),
                crate::store::schema::META_INLINE_ONLY_SWEPT,
            )
            .unwrap();

            assert_eq!(
                mark_inline_only_rows(&fx.store, &fx.blobs, "acct").unwrap(),
                1
            );
            assert_eq!(
                mark_inline_only_rows(&fx.store, &fx.blobs, "acct").unwrap(),
                0
            );
            let due: Vec<i64> = attachment_repair_candidates(&fx.store, "acct", "inbox", 0, 10)
                .unwrap()
                .into_iter()
                .map(|c| c.row_id)
                .collect();
            assert_eq!(due, vec![row]);
            assert!(!has_attachments(&fx, row), "no paperclip while it waits");

            attach_missing_attachments(
                &fx.store,
                &fx.blobs,
                row,
                None,
                &[att("image001.png", LOGO, "image001.png@01DA.0000")],
            )
            .unwrap();
            assert!(listed(&fx, row).is_empty());
            assert!(!has_attachments(&fx, row));
            assert!(
                attachment_repair_candidates(&fx.store, "acct", "inbox", i64::MAX, 10)
                    .unwrap()
                    .is_empty()
            );
        }

        /// A store written before the two columns gains them on its next
        /// open, with no rebuild, and its references read as unmarked.
        #[test]
        fn an_older_store_gains_the_inline_columns_on_open() {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("store.sqlite3");
            {
                let store = Store::open(&path).unwrap();
                store
                    .conn()
                    .execute_batch(
                        "ALTER TABLE message_blobs DROP COLUMN content_id;
                         ALTER TABLE message_blobs DROP COLUMN is_inline;",
                    )
                    .unwrap();
            }
            let store = Store::open(&path).unwrap();
            let columns: i64 = store
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('message_blobs')
                     WHERE name IN ('content_id', 'is_inline')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(columns, 2);
            assert!(inline_lookup_candidates(&store, "acct", "inbox", 10)
                .unwrap()
                .is_empty());
        }
    }

    /// PERSO-147: the conversation fallback at ingest and the one-shot
    /// re-thread of the Graph rows an older build stored without signals.
    mod rethread {
        use super::*;
        use std::collections::HashMap;
        use tempfile::TempDir;

        struct Fixture {
            _dir: TempDir,
            store: Store,
            blobs: BlobStore,
        }

        fn fixture() -> Fixture {
            let dir = TempDir::new().unwrap();
            let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
            let blobs = BlobStore::new(dir.path().join("blobs"));
            Fixture {
                _dir: dir,
                store,
                blobs,
            }
        }

        /// A Graph row as a pre-PERSO-147 build stored it: no raw message, no
        /// headers, no conversation, so it roots its own thread.
        fn old_graph_row(fx: &Fixture, mailbox: &str, mid: &str, date: &str) -> i64 {
            let mut e = email(mid);
            e.message_id = Some(mid.into());
            e.date = date.into();
            ingest_message(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox,
                    uid: graph_uid(mid),
                    email: &e,
                    raw: None,
                },
            )
            .unwrap()
            .row_id
        }

        /// An IMAP row, threaded from its raw bytes.
        fn imap_row(fx: &Fixture, mailbox: &str, uid: i64, mid: &str, irt: Option<&str>) -> i64 {
            let mut e = email(mid);
            e.message_id = Some(mid.into());
            let raw = match irt {
                Some(p) => format!(
                    "Message-ID: {mid}\r\nIn-Reply-To: {p}\r\nReferences: {p}\r\n\r\nbody\r\n"
                ),
                None => format!("Message-ID: {mid}\r\n\r\nbody\r\n"),
            };
            ingest_message(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox,
                    uid,
                    email: &e,
                    raw: Some(raw.as_bytes()),
                },
            )
            .unwrap()
            .row_id
        }

        fn thread_of(fx: &Fixture, row: i64) -> String {
            fx.store
                .conn()
                .query_row("SELECT thread_id FROM messages WHERE id = ?1", [row], |r| {
                    r.get(0)
                })
                .unwrap()
        }

        fn conversation_of(fx: &Fixture, row: i64) -> Option<String> {
            fx.store
                .conn()
                .query_row(
                    "SELECT conversation_id FROM messages WHERE id = ?1",
                    [row],
                    |r| r.get(0),
                )
                .unwrap()
        }

        fn hint(irt: Option<&str>, conversation: &str) -> ThreadHints {
            ThreadHints {
                in_reply_to: irt.map(str::to_string),
                references: irt.map(str::to_string),
                conversation_id: Some(conversation.to_string()),
            }
        }

        fn rethread(
            fx: &Fixture,
            mailbox: &str,
            hints: &HashMap<String, ThreadHints>,
        ) -> RethreadTally {
            let candidates = rethread_candidates(&fx.store, "acct", mailbox).unwrap();
            rethread_rows(&fx.store, "acct", &candidates, hints, true).unwrap()
        }

        #[test]
        fn hints_thread_a_rawless_row_by_its_headers() {
            let fx = fixture();
            let parent = imap_row(&fx, "sent", 1, "<p@x>", None);
            let mut e = email("reply");
            e.message_id = Some("<r@x>".into());
            let outcome = ingest_message_threaded(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid: graph_uid("<r@x>"),
                    email: &e,
                    raw: None,
                },
                &RebindPolicy::Always,
                Some(&hint(Some("<p@x>"), "C")),
            )
            .unwrap();
            assert_eq!(outcome.thread_id, thread_of(&fx, parent));
            assert_eq!(conversation_of(&fx, outcome.row_id).as_deref(), Some("C"));
        }

        /// PERSO-363, on Graph rows: a reply whose headers name a parent of
        /// another conversation, its inbox copy stored before that parent
        /// and its archive copy after it. The inbox copy roots a thread of
        /// its own; the archive copy follows the headers, and takes that
        /// thread along into the parent's, so the message sits in one.
        #[test]
        fn a_copy_that_follows_the_headers_takes_the_earlier_copies_along() {
            let fx = fixture();
            let graph_row = |mailbox: &str, mid: &str, hints: ThreadHints| -> i64 {
                let mut e = email(mid);
                e.message_id = Some(mid.into());
                ingest_message_threaded(
                    &fx.store,
                    &fx.blobs,
                    &IngestInput {
                        account: "acct",
                        mailbox,
                        uid: graph_uid(mid),
                        email: &e,
                        raw: None,
                    },
                    &RebindPolicy::Always,
                    Some(&hints),
                )
                .unwrap()
                .row_id
            };
            // The inbox copy carries no headers, so the parent's arrival
            // cannot gather it as a reply; only the archive copy's can.
            let in_inbox = graph_row("inbox", "<r@x>", hint(None, "C2"));
            let parent = graph_row("archive", "<p@x>", hint(None, "C1"));
            assert_ne!(thread_of(&fx, in_inbox), thread_of(&fx, parent));

            let archived = graph_row("archive", "<r@x>", hint(Some("<p@x>"), "C2"));
            assert_eq!(thread_of(&fx, archived), thread_of(&fx, parent));
            assert_eq!(thread_of(&fx, in_inbox), thread_of(&fx, parent));
        }

        /// A Graph row threaded by `hints`, its UID derived from `mid`.
        fn graph_row(fx: &Fixture, mailbox: &str, mid: &str, hints: ThreadHints) -> i64 {
            let mut e = email(mid);
            e.message_id = Some(mid.into());
            ingest_message_threaded(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox,
                    uid: graph_uid(mid),
                    email: &e,
                    raw: None,
                },
                &RebindPolicy::Always,
                Some(&hints),
            )
            .unwrap()
            .row_id
        }

        /// PERSO-363: a reply's inbox copy stored before its parent joins a
        /// stranger by their shared conversation. Once the parent and the
        /// archive copy are stored, both copies sit in the parent's thread
        /// and the stranger, which no header links, stays in its own.
        #[test]
        fn a_stranger_sharing_the_replys_conversation_stays_in_its_thread() {
            let fx = fixture();
            let stranger = graph_row(&fx, "inbox", "<s@x>", hint(None, "C2"));
            let in_inbox = graph_row(&fx, "inbox", "<r@x>", hint(Some("<p@x>"), "C2"));
            assert_eq!(thread_of(&fx, in_inbox), thread_of(&fx, stranger));

            let parent = graph_row(&fx, "archive", "<p@x>", hint(None, "C1"));
            let archived = graph_row(&fx, "archive", "<r@x>", hint(Some("<p@x>"), "C2"));
            assert_eq!(thread_of(&fx, archived), thread_of(&fx, parent));
            assert_eq!(thread_of(&fx, in_inbox), thread_of(&fx, parent));
            assert_eq!(thread_of(&fx, stranger), "<s@x>");
        }

        /// PERSO-363: two messages that share a reused Message-ID, each a
        /// reply in its own conversation. The second one's arrival moves
        /// neither the first nor anything of the first one's thread.
        #[test]
        fn a_reused_message_id_does_not_merge_two_conversations() {
            let fx = fixture();
            let a = graph_row(&fx, "inbox", "<a@x>", hint(None, "C1"));
            let b = graph_row(&fx, "inbox", "<b@x>", hint(Some("<a@x>"), "C1"));
            let first = graph_row(&fx, "inbox", "<dup@x>", hint(Some("<a@x>"), "C1"));
            let answer = graph_row(&fx, "inbox", "<e@x>", hint(Some("<dup@x>"), "C1"));
            let p2 = graph_row(&fx, "inbox", "<p2@x>", hint(None, "C2"));

            let second = graph_row(&fx, "archive", "<dup@x>", hint(Some("<p2@x>"), "C2"));
            assert_eq!(thread_of(&fx, second), thread_of(&fx, p2));
            for row in [a, b, first, answer] {
                assert_eq!(thread_of(&fx, row), "<a@x>", "row {row}");
            }
        }

        /// PERSO-363: both copies of a reply, and a reply to it, are stored
        /// before the parent the reply's headers name, in a conversation a
        /// stranger shares. The parent's arrival gathers the reply's copies
        /// and its answer into the parent's thread, and leaves the stranger.
        #[test]
        fn a_parent_stored_after_both_copies_of_its_reply_gathers_them() {
            let fx = fixture();
            let stranger = graph_row(&fx, "inbox", "<s@x>", hint(None, "C2"));
            let in_inbox = graph_row(&fx, "inbox", "<r@x>", hint(Some("<p@x>"), "C2"));
            let archived = graph_row(&fx, "archive", "<r@x>", hint(Some("<p@x>"), "C2"));
            let answer = graph_row(&fx, "inbox", "<rr@x>", hint(Some("<r@x>"), "C2"));

            let parent = graph_row(&fx, "archive", "<p@x>", hint(None, "C1"));
            for row in [in_inbox, archived, answer] {
                assert_eq!(thread_of(&fx, row), thread_of(&fx, parent), "row {row}");
            }
            assert_eq!(thread_of(&fx, stranger), "<s@x>");
        }

        /// On an IMAP server with no conversation id, a parent stored after
        /// its reply gathers it, rather than rooting a thread of its own.
        #[test]
        fn a_parent_stored_after_its_reply_gathers_it_without_a_conversation() {
            let fx = fixture();
            let reply = imap_row(&fx, "inbox", 1, "<r@x>", Some("<p@x>"));
            let parent = imap_row(&fx, "inbox", 2, "<p@x>", None);
            assert_eq!(thread_of(&fx, reply), thread_of(&fx, parent));
        }

        /// The raw bytes win over hints, and a row without hints stays `NULL`.
        #[test]
        fn raw_headers_win_over_hints() {
            let fx = fixture();
            let a = imap_row(&fx, "inbox", 1, "<a@x>", None);
            let b = imap_row(&fx, "inbox", 2, "<b@x>", None);
            let mut e = email("c");
            e.message_id = Some("<c@x>".into());
            let raw = b"Message-ID: <c@x>\r\nIn-Reply-To: <a@x>\r\n\r\nbody\r\n";
            let outcome = ingest_message_threaded(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid: 3,
                    email: &e,
                    raw: Some(raw),
                },
                &RebindPolicy::Always,
                Some(&hint(Some("<b@x>"), "")),
            )
            .unwrap();
            assert_eq!(outcome.thread_id, thread_of(&fx, a));
            assert_ne!(outcome.thread_id, thread_of(&fx, b));
            assert_eq!(conversation_of(&fx, a), None, "an IMAP row was never asked");
        }

        /// The child is stored before its parent, both by an older build; the
        /// re-thread puts them in one conversation in either processing order.
        #[test]
        fn a_parent_stored_after_its_reply_joins_it() {
            for (parent_date, reply_date) in [
                // Dated in order: the parent is re-threaded first.
                (
                    "Mon, 21 Oct 2026 20:12:00 +0000",
                    "Mon, 21 Oct 2026 20:13:00 +0000",
                ),
                // Dated out of order: the reply is re-threaded first.
                (
                    "Mon, 21 Oct 2026 20:14:00 +0000",
                    "Mon, 21 Oct 2026 20:13:00 +0000",
                ),
            ] {
                let fx = fixture();
                let reply = old_graph_row(&fx, "inbox", "<r@x>", reply_date);
                let parent = old_graph_row(&fx, "inbox", "<p@x>", parent_date);
                assert_ne!(thread_of(&fx, reply), thread_of(&fx, parent));

                let hints = HashMap::from([
                    ("<p@x>".to_string(), hint(None, "C")),
                    ("<r@x>".to_string(), hint(Some("<p@x>"), "C")),
                ]);
                let tally = rethread(&fx, "inbox", &hints);
                assert_eq!(tally.updated, 2);
                assert_eq!(thread_of(&fx, reply), thread_of(&fx, parent));
                assert_eq!(conversation_of(&fx, reply).as_deref(), Some("C"));

                // Idempotent: nothing is owed a second look.
                assert!(rethread_candidates(&fx.store, "acct", "inbox")
                    .unwrap()
                    .is_empty());
                assert_eq!(rethread(&fx, "inbox", &hints), RethreadTally::default());
            }
        }

        /// A message held in the inbox and in Archive, and a local Sent reply
        /// threaded onto the inbox copy: re-threading the inbox copy into its
        /// parent's conversation moves the Archive copy and the Sent reply too.
        #[test]
        fn copies_across_mailboxes_move_together() {
            let fx = fixture();
            let root = imap_row(&fx, "sent", 1, "<root@x>", None);
            let inbox = old_graph_row(&fx, "inbox", "<m@x>", "Mon, 21 Oct 2026 20:12:00 +0000");
            let archive = old_graph_row(&fx, "archive", "<m@x>", "Mon, 21 Oct 2026 20:12:00 +0000");
            let answer = imap_row(&fx, "sent", 2, "<s@x>", Some("<m@x>"));
            assert_eq!(thread_of(&fx, inbox), "<m@x>");
            assert_eq!(thread_of(&fx, answer), "<m@x>");

            let hints = HashMap::from([("<m@x>".to_string(), hint(Some("<root@x>"), "C"))]);
            let tally = rethread(&fx, "inbox", &hints);
            assert_eq!((tally.updated, tally.merged), (1, 1));
            let root_thread = thread_of(&fx, root);
            for row in [inbox, archive, answer] {
                assert_eq!(thread_of(&fx, row), root_thread, "row {row}");
            }
            // The Archive copy is re-threaded on its own pass and stays put.
            let tally = rethread(&fx, "archive", &hints);
            assert_eq!((tally.updated, tally.merged), (1, 0));
            assert_eq!(thread_of(&fx, archive), root_thread);
            // The local Sent rows carry their bytes and are never candidates.
            assert!(rethread_candidates(&fx.store, "acct", "sent")
                .unwrap()
                .is_empty());
        }

        /// D3j: the merge a server's thread ids make records each row it
        /// moves, with the key it left, as a re-thread once it committed, so
        /// the publisher sends the conversation patch of both conversations;
        /// a pass that moves nothing records nothing.
        #[test]
        fn a_merge_records_every_row_it_moves_with_the_key_it_left() {
            let fx = fixture();
            let (_listener, heard) = listen(fx._dir.path());
            let root = imap_row(&fx, "sent", 1, "<root@x>", None);
            let inbox = old_graph_row(&fx, "inbox", "<m@x>", "Mon, 21 Oct 2026 20:12:00 +0000");
            let archive = old_graph_row(&fx, "archive", "<m@x>", "Mon, 21 Oct 2026 20:12:00 +0000");
            let answer = imap_row(&fx, "sent", 2, "<s@x>", Some("<m@x>"));
            let alone = old_graph_row(&fx, "inbox", "<n@x>", "Mon, 21 Oct 2026 20:13:00 +0000");
            // A row with no thread at all, keyed by its own Message-ID.
            fx.store
                .conn()
                .execute(
                    "UPDATE messages SET thread_id = NULL WHERE id = ?1",
                    [alone],
                )
                .unwrap();
            heard.lock().unwrap().clear();

            let hints = HashMap::from([
                ("<m@x>".to_string(), hint(Some("<root@x>"), "C")),
                ("<n@x>".to_string(), hint(Some("<root@x>"), "C")),
            ]);
            let tally = rethread(&fx, "inbox", &hints);
            assert_eq!(tally.merged, 2);
            let moved = |id: i64, mid: &str, mailbox: &str, from: &str| crate::sync::Listed {
                id,
                message_id: mid.to_string(),
                mailbox: mailbox.to_string(),
                change: crate::sync::ListedChange::Rethreaded,
                thread: Some(from.to_string()),
            };
            assert_eq!(
                *heard.lock().unwrap(),
                vec![crate::sync::ListedChanges {
                    rows: vec![
                        moved(inbox, "<m@x>", "inbox", "<m@x>"),
                        moved(archive, "<m@x>", "archive", "<m@x>"),
                        moved(answer, "<s@x>", "sent", "<m@x>"),
                        moved(alone, "<n@x>", "inbox", "<n@x>"),
                    ],
                    ..Default::default()
                }]
            );
            assert_eq!(thread_of(&fx, alone), thread_of(&fx, root));

            heard.lock().unwrap().clear();
            let tally = rethread(&fx, "archive", &hints);
            assert_eq!(tally.merged, 0);
            assert!(heard.lock().unwrap().is_empty(), "nothing moved");
        }

        /// Headers that name nothing stored fall back to the conversation; a
        /// row the complete listing does not name is settled, and one an
        /// incomplete listing does not name stays owed.
        #[test]
        fn the_conversation_threads_what_the_headers_cannot_and_absent_rows_settle() {
            let fx = fixture();
            let first = old_graph_row(&fx, "inbox", "<a@x>", "Mon, 21 Oct 2026 10:00:00 +0000");
            let second = old_graph_row(&fx, "inbox", "<b@x>", "Mon, 21 Oct 2026 11:00:00 +0000");
            let gone = old_graph_row(&fx, "inbox", "<gone@x>", "Mon, 21 Oct 2026 12:00:00 +0000");
            let hints = HashMap::from([
                ("<a@x>".to_string(), hint(None, "C")),
                ("<b@x>".to_string(), hint(Some("<elsewhere@x>"), "C")),
            ]);

            let candidates = rethread_candidates(&fx.store, "acct", "inbox").unwrap();
            let tally = rethread_rows(&fx.store, "acct", &candidates, &hints, false).unwrap();
            assert_eq!((tally.updated, tally.settled), (2, 0));
            assert_eq!(thread_of(&fx, second), thread_of(&fx, first));
            assert_eq!(
                conversation_of(&fx, gone),
                None,
                "a short listing proves nothing"
            );

            let tally = rethread(&fx, "inbox", &hints);
            assert_eq!((tally.updated, tally.settled), (0, 1));
            assert_eq!(conversation_of(&fx, gone).as_deref(), Some(""));
            assert_eq!(thread_of(&fx, gone), "<gone@x>", "its thread is left alone");
            assert!(rethread_candidates(&fx.store, "acct", "inbox")
                .unwrap()
                .is_empty());
        }

        /// A store written before the column gains it on its next open.
        #[test]
        fn an_older_store_gains_the_conversation_column_on_open() {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("store.sqlite3");
            {
                let store = Store::open(&path).unwrap();
                store
                    .conn()
                    .execute_batch(
                        "DROP INDEX messages_conversation;
                         ALTER TABLE messages DROP COLUMN conversation_id;",
                    )
                    .unwrap();
            }
            let store = Store::open(&path).unwrap();
            assert!(rethread_candidates(&store, "acct", "inbox")
                .unwrap()
                .is_empty());
            let indexed: bool = store
                .conn()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'messages_conversation')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(indexed);
        }

        /// An ingest of `mid` on `uid` of the inbox that was handed the raw
        /// bytes, as a download is, and the conversation id its server
        /// answered beside them; the row's id.
        fn download(fx: &Fixture, uid: i64, mid: &str, conversation: Option<&str>) -> i64 {
            let mut e = email(mid);
            e.message_id = Some(mid.into());
            let raw = format!("Message-ID: {mid}\r\n\r\nbody\r\n");
            ingest_message_threaded(
                &fx.store,
                &fx.blobs,
                &IngestInput {
                    account: "acct",
                    mailbox: "inbox",
                    uid,
                    email: &e,
                    raw: Some(raw.as_bytes()),
                },
                &RebindPolicy::Always,
                ThreadHints::conversation(conversation).as_ref(),
            )
            .unwrap()
            .row_id
        }

        /// PERSO-211 left one rule to an ingest handed no raw bytes, which is
        /// every ingest that brings a Graph conversation id: a row that has
        /// its thread and a `NULL` conversation takes the id the update
        /// brings, as it did before a Gmail download left such a row owed to
        /// its re-thread, and so does a row holding the empty string.
        #[test]
        fn an_update_handed_no_raw_bytes_writes_the_conversation_it_brings() {
            let fx = fixture();
            let update = |mid: &str, conversation: &str| {
                let mut e = email(mid);
                e.message_id = Some(mid.into());
                ingest_message_threaded(
                    &fx.store,
                    &fx.blobs,
                    &IngestInput {
                        account: "acct",
                        mailbox: "inbox",
                        uid: graph_uid(mid),
                        email: &e,
                        raw: None,
                    },
                    &RebindPolicy::Always,
                    Some(&hint(None, conversation)),
                )
                .unwrap()
            };
            let row = old_graph_row(&fx, "inbox", "<g@x>", "Mon, 01 Jan 2024 12:00:00 +0000");
            let thread = thread_of(&fx, row);
            assert_eq!(conversation_of(&fx, row), None);

            let outcome = update("<g@x>", "C");
            assert_eq!((outcome.row_id, outcome.inserted), (row, false));
            assert_eq!(conversation_of(&fx, row).as_deref(), Some("C"));
            assert_eq!(
                thread_of(&fx, row),
                thread,
                "an existing row keeps its thread"
            );

            let asked = old_graph_row(&fx, "inbox", "<h@x>", "Mon, 01 Jan 2024 12:00:00 +0000");
            update("<h@x>", "");
            assert_eq!(conversation_of(&fx, asked).as_deref(), Some(""));
            update("<h@x>", "D");
            assert_eq!(conversation_of(&fx, asked).as_deref(), Some("D"));
        }

        /// What a download leaves owed to the Gmail re-thread is bounded by
        /// what the download brings (PERSO-211). A row the re-thread settled
        /// with the empty string stays settled when its message is downloaded
        /// again with no thread id, or from a server nobody asked, so a
        /// message Gmail names no thread for is not asked about after every
        /// download; only an id makes it owed again, and a row never asked
        /// about stays owed whatever the download brings.
        #[test]
        fn a_download_makes_a_settled_row_owed_again_only_when_it_brings_an_id() {
            let fx = fixture();
            let owed = |fx: &Fixture| -> Vec<i64> {
                rethread_candidates_by_uid(&fx.store, "acct", "inbox")
                    .unwrap()
                    .into_iter()
                    .map(|(_, candidate)| candidate.row_id)
                    .collect()
            };
            let row = download(&fx, 1, "<m@x>", None);
            assert_eq!(owed(&fx), vec![row], "stored without a thread id");
            assert_eq!(download(&fx, 1, "<m@x>", Some("7")), row);
            assert_eq!(
                conversation_of(&fx, row),
                None,
                "kept its thread: still owed"
            );

            // The re-thread asks, and the server answers nothing for the row.
            let candidates: Vec<RethreadCandidate> =
                rethread_candidates_by_uid(&fx.store, "acct", "inbox")
                    .unwrap()
                    .into_iter()
                    .map(|(_, candidate)| candidate)
                    .collect();
            let tally =
                rethread_rows_by_id(&fx.store, "acct", &candidates, &HashMap::new(), true).unwrap();
            assert_eq!(tally.settled, 1);
            assert_eq!(conversation_of(&fx, row).as_deref(), Some(""));

            download(&fx, 1, "<m@x>", Some(""));
            assert_eq!(conversation_of(&fx, row).as_deref(), Some(""));
            download(&fx, 1, "<m@x>", None);
            assert_eq!(conversation_of(&fx, row).as_deref(), Some(""));
            assert!(owed(&fx).is_empty(), "nothing to ask again");

            download(&fx, 1, "<m@x>", Some("7"));
            assert_eq!(conversation_of(&fx, row), None);
            assert_eq!(
                owed(&fx),
                vec![row],
                "the server named a thread: owed again"
            );
        }
    }

    #[test]
    fn snippets_collapse_whitespace_and_are_bounded() {
        assert_eq!(snippet_for("hello\r\n\r\n  world\t"), "hello world");
        assert_eq!(
            snippet_for(&"x ".repeat(400)).chars().count(),
            SNIPPET_CHARS
        );
    }

    /// PERSO-291: the list preview of a body that opens with hundreds of
    /// blank lines (one holding the space of a quoted-printable `=20`) is its
    /// text, since collapsing every whitespace run already drops what
    /// `mp_core::body::for_reading` drops, so the snippet stored at ingest
    /// needs no second cleaning.
    #[test]
    fn the_snippet_of_a_body_opening_with_blank_lines_is_its_text() {
        let body = format!(
            "{} \r\nDear Sir,\r\n\r\n\r\n\r\nthanks.\r\n{}",
            "\r\n".repeat(314),
            "\r\n".repeat(14)
        );
        assert_eq!(snippet_for(&body), "Dear Sir, thanks.");
        assert_eq!(
            snippet_for(&body),
            snippet_for(&mp_core::body::for_reading(&body))
        );
    }
}
