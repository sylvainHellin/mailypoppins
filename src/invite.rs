//! The send-side half of iMIP that reads an account (#0126, P5-U10a).
//!
//! The ICS building, the RSVP reply and the date/duration grammar are
//! [`mp_core::invite`] and are re-exported here, so `crate::invite::Rsvp`,
//! `crate::invite::build_invite_ics` and the rest resolve as they did when
//! this file held all of it. What stayed is the one function that needs an
//! account: `plan_invite` reads the account's auth method to refuse Graph, its
//! `default_from` for the `ORGANIZER`, and `send::split_addresses` for the
//! attendee list. Beside it, the organizer's changes to an invitation already
//! sent (PERSO-204): the sent copy read back out of the store, the messages
//! an update or a cancellation sends, and the iMIP message every one of them
//! (the first invitation included) is built into.

use anyhow::{anyhow, Result};

use crate::calendar_model::EventTime;
use crate::calendar_write::EventPatch;
use crate::types::{EmailDraft, EmailFrontmatter, EmailStatus};

pub use mp_core::invite::*;

/// One sentence, refused in two places: the client, which must not preview an
/// invitation it is going to refuse, and `send.invite`, which refuses it before
/// it looks at anything else so a GUI can disable the action with its reason.
pub const GRAPH_REFUSAL: &str = "Sending an invitation by mail is not supported for Graph \
                                 accounts yet (Graph calendar send is tracked by #0036, \
                                 blocked on #0035). Use an SMTP-configured account.";

/// An invitation sent by mail (`send.invite`), as `mp event create` names it
/// for an account without a server calendar (PERSO-437), unresolved.
#[derive(Debug, Clone, Default)]
pub struct InviteRequest {
    pub to: Option<String>,
    pub cc: Option<String>,
    pub subject: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub duration: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    /// The IANA zone a wall-clock `start` or `end` is read in; the process's
    /// local zone when absent.
    pub zone: Option<String>,
    /// `Some(true)` insists on bare dates, as `event.create`'s `all_day`
    /// does; a bare-date `start` makes an all-day event either way.
    pub all_day: Option<bool>,
    /// `SEQUENCE`, `None` for a new invitation (0). An update of one already
    /// sent passes that invitation's UID to [`plan_invite`] and a higher
    /// sequence here.
    pub sequence: Option<u32>,
}

/// One validated invitation: the preview the client renders and the `VEVENT`
/// the daemon builds, from one resolution of the same flags.
#[derive(Debug, Clone)]
pub struct InvitePlan {
    /// The event `SUMMARY`, which is also the message subject.
    pub subject: String,
    /// The `To:` header, exactly as it was typed.
    pub to_field: Option<String>,
    /// The `Cc:` header, likewise.
    pub cc_field: Option<String>,
    /// The spec the ICS is built from.
    pub spec: InviteSpec,
    /// The human-readable body: the description, or a one-line summary.
    pub body: String,
}

/// Validate one invitation request against the account that would send it.
///
/// The order of the refusals is the contract, because it is the order the user
/// has always met them in: the account first (`ANO-4`, decided before anything
/// else about the invitation is looked at), then the subject, the start, the
/// times, the recipients and the organizer.
///
/// `uid` is the client's when it has already previewed one, so the UID the user
/// read is the UID that goes out, or the earlier invitation's when the user is
/// sending an update (`mp event create --uid`), and minted here otherwise.
pub fn plan_invite(
    account: &crate::config::AccountConfig,
    request: &InviteRequest,
    uid: Option<&str>,
) -> Result<InvitePlan> {
    if account.auth_method == crate::config::AuthMethod::Graph {
        return Err(anyhow!("{GRAPH_REFUSAL}"));
    }
    let subject = request
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("An invitation needs a summary"))?;
    let start = request
        .start
        .as_deref()
        .ok_or_else(|| anyhow!("An invitation needs a start"))?;
    let (end, duration) = (request.end.as_deref(), request.duration.as_deref());
    let span = match request.zone.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => {
            let zone = crate::calendar_model::parse_zone(name).ok_or_else(|| {
                anyhow!("unknown time zone {name:?}; use an IANA name like Europe/Berlin")
            })?;
            resolve_span_in(start, end, duration, zone)?
        }
        _ => resolve_span(start, end, duration)?,
    };
    if request.all_day == Some(true) && matches!(span, EventSpan::Timed { .. }) {
        return Err(anyhow!(
            "An all-day event takes bare dates (2026-11-18), not times"
        ));
    }

    // Attendees from --to/--cc (deduplicated, bare addresses). The To/Cc
    // headers keep the full form; ATTENDEE lines take the extracted address.
    let to_field = request.to.as_deref().filter(|s| !s.trim().is_empty());
    let cc_field = request.cc.as_deref().filter(|s| !s.trim().is_empty());
    let mut attendees: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for field in [to_field, cc_field].into_iter().flatten() {
        for raw in crate::send::split_addresses(field) {
            let address = crate::parse::extract_email_address(&raw);
            if !address.is_empty() && seen.insert(address.to_lowercase()) {
                attendees.push(address);
            }
        }
    }
    if attendees.is_empty() {
        return Err(anyhow!(
            "An invitation by mail needs at least one attendee: --to or --cc"
        ));
    }

    // ORGANIZER = the sending account's primary address (it must match, or
    // Exchange silently drops the invitation).
    let organizer = crate::parse::extract_email_address(&account.default_from);
    if organizer.is_empty() {
        return Err(anyhow!(
            "Account has no usable primary address (default_from); cannot set ORGANIZER"
        ));
    }

    // A UID the caller names is written into the VEVENT as it is: it has to be
    // one line of text, or the update would name a different event.
    let uid = match uid.map(str::trim) {
        Some("") => return Err(anyhow!("--uid is empty")),
        Some(u) if u.chars().any(char::is_control) => {
            return Err(anyhow!("--uid must be a single line of text"))
        }
        Some(u) => u.to_string(),
        None => generate_uid(&organizer),
    };

    let body = request
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("You are invited to: {subject}"));

    Ok(InvitePlan {
        subject: subject.to_string(),
        to_field: to_field.map(str::to_string),
        cc_field: cc_field.map(str::to_string),
        spec: InviteSpec {
            uid,
            sequence: request.sequence.unwrap_or(0),
            organizer,
            attendees,
            summary: subject.to_string(),
            span,
            location: request.location.clone().filter(|s| !s.trim().is_empty()),
            description: request.description.clone().filter(|s| !s.trim().is_empty()),
        },
        body,
    })
}

/// One iTIP message an organizer sends: an invitation, an update or a
/// cancellation, before it is built into MIME by [`itip_built`].
#[derive(Debug, Clone)]
pub struct ItipMessage {
    pub subject: String,
    /// The `To:` header, as typed for a first invitation, the attendees
    /// joined for a change.
    pub to: Option<String>,
    pub cc: Option<String>,
    /// The human-readable body.
    pub body: String,
    /// The `VCALENDAR`, whose `METHOD` names the MIME part's `method`.
    pub ics: String,
}

/// The iMIP message `message` is, from `account`, built by the one MIME
/// builder every send uses: `multipart/mixed` around the text, the HTML and
/// the inline `text/calendar` part, with the same bytes as `invite.ics`.
///
/// The draft it goes through is synthetic and never written: the Sent copy
/// is the outbox's (#0037).
pub fn itip_built(
    account: &crate::config::AccountConfig,
    default_from: &str,
    email: &crate::config::EmailSettings,
    signature: Option<&str>,
    message: &ItipMessage,
) -> Result<crate::send::BuiltMessage> {
    let event = crate::calendar::parse_ics(message.ics.as_bytes())
        .map(|p| crate::calendar::event_frontmatter(&p));
    let draft = EmailDraft {
        path: std::path::PathBuf::from(format!(
            "{}-invite-{}.md",
            chrono::Utc::now().format("%Y%m%d-%H%M%S"),
            crate::parse::slugify_subject(&message.subject)
        )),
        frontmatter: EmailFrontmatter {
            id: None,
            date: None,
            to: message.to.clone(),
            cc: message.cc.clone(),
            bcc: None,
            subject: message.subject.clone(),
            status: EmailStatus::Approved,
            from: Some(account.default_from.clone()),
            reply_to: None,
            attachments: None,
            sent_at: None,
            sent_via: None,
            message_id: None,
            in_reply_to: None,
            forwarded_from: None,
            signature: None,
            event,
            server_message_id: None,
            conflict_of: None,
            replaces: None,
        },
        body_markdown: message.body.clone(),
    };
    // An invitation is a fresh message, never a reply: no parent to thread
    // under.
    crate::send::build_draft_message(
        &draft,
        default_from,
        email,
        signature,
        Some(&message.ics),
        None,
    )
}

/// An invitation the account organised, as one stored row holds it, and the
/// `SEQUENCE` its next version goes out with.
#[derive(Debug, Clone)]
pub struct OrganizedRow {
    pub invite: OrganizedInvite,
    /// Above every REQUEST and CANCEL of the `UID` the account holds
    /// ([`crate::reconcile::next_sequence`]).
    pub next_sequence: u32,
    /// The occurrences of the series cancelled already: the
    /// `RECURRENCE-ID`s the account's cancellations of this version or a
    /// later one name and no later REQUEST of that occurrence re-issued
    /// ([`crate::reconcile::StatusIndex::cancelled_occurrences`]), in
    /// [`crate::calendar::ParsedEvent::recurrence_id`]'s form.
    pub cancelled_occurrences: Vec<String>,
}

/// The invitation on row `row_id` of `account`'s store, refused unless the
/// account organised it: its `ORGANIZER` is the account's primary address,
/// the address an update or a cancellation goes out from (Exchange drops a
/// mismatch), and the row is the account's own sent copy, as the agenda's
/// `is_organizer` asks ([`crate::reconcile::is_sent_copy`]): a REQUEST that
/// names the account as its organizer and arrived in the inbox is one
/// anyone could forge, and changing it would mail its attendees from the
/// account.
pub fn organized_row(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &crate::config::AccountConfig,
    row_id: i64,
) -> Result<OrganizedRow> {
    let ics = crate::store::read::load_invite_ics(store, blobs, row_id).ok_or_else(|| {
        anyhow!(
            "Row {row_id} of {} carries no invitation to change",
            account.name
        )
    })?;
    let invite = organized_from_ics(&ics)?;
    let own = crate::parse::extract_email_address(&account.default_from);
    if !invite.organizer.eq_ignore_ascii_case(&own) {
        return Err(anyhow!(
            "{} was organised by {}, not by {}: only its organizer changes or cancels it, \
             and an invitation you were sent can only be answered (event.respond)",
            invite.title(),
            invite.organizer,
            account.name
        ));
    }
    let mailbox = crate::store::read::find_by_id(store, row_id)?
        .map(|row| row.mailbox)
        .unwrap_or_default();
    if !crate::reconcile::is_sent_copy(&mailbox) {
        return Err(anyhow!(
            "{} names {} as its organizer but was received in {mailbox}, not sent from it: mp \
             changes or cancels only the sent copy of an invitation the account organised, and \
             an invitation you were sent can only be answered (event.respond)",
            invite.title(),
            account.name
        ));
    }
    let held = crate::reconcile::load_invites(store, blobs, &account.name);
    let next_sequence = crate::reconcile::next_sequence(&held, &invite.uid, invite.sequence);
    let cancelled_occurrences =
        crate::reconcile::fold_status(&held).cancelled_occurrences(&invite.uid, invite.sequence);
    Ok(OrganizedRow {
        invite,
        next_sequence,
        cancelled_occurrences,
    })
}

/// An earlier change of an invitation the outbox holds with no final
/// verdict yet ([`unsettled_change`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsettledChange {
    /// The outbox row, as `mp outbox retry|discard` names it.
    pub row_id: i64,
    pub stage: Unsettled,
    /// Until when the outbox retries the row on its own, as a unix time,
    /// when it is [`Unsettled::Queued`] because its last pass never reached
    /// the server ([`crate::outbox::OutboxRow::retry_until`], PERSO-330).
    pub retry_until: Option<i64>,
    /// Whether some attendee may hold it already, so a discard keeps its
    /// version on the agenda ([`crate::outbox::someone_may_hold`]).
    pub held: bool,
}

/// Where an earlier change of an invitation stands in the outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsettled {
    /// `pending_send`: never handed to the server, deferred by it (a 4xx)
    /// for some recipient, or failed by the transport before any took it;
    /// a later pass submits it on its own.
    Queued,
    /// `sent_pending_append`: the server took it and its copy is not filed
    /// in Sent yet, where the agenda reads it; a later pass files it.
    Filing,
    /// `failed` with a recipient that has no verdict: the submission
    /// started and the server never answered for them, who may hold it; the
    /// row is parked for a human (`mp outbox retry` or `discard`).
    Unconfirmed,
    /// `failed` with every recipient still owed one the transport never
    /// reached (the lookup, the connect or the TLS handshake failed), so
    /// none of them holds it, though an earlier pass may have delivered it to
    /// others ([`UnsettledChange::held`]); parked for a human as
    /// [`Unsettled::Unconfirmed`] is ([`crate::outbox::OutboxRow::may_be_delivered`],
    /// PERSO-330).
    Unsent,
}

/// The oldest outbox row of `account` that carries a `REQUEST` or `CANCEL`
/// of the invitation `uid`, read from its iCalendar part, and has no final
/// verdict yet, or `None` when every change of it is settled.
///
/// Final is `done` (every recipient took it or refused it for good, its
/// copy filed or none owed) and `failed` with every recipient refused for
/// good, a change that went nowhere. Anything else is [`Unsettled`]: the
/// agenda still shows the version before that change, and its
/// `SEQUENCE` is not counted by [`crate::reconcile::next_sequence`], so a
/// change built now would go to the old attendees at a sequence the queued
/// one shares or tops (PERSO-204). A row whose bytes cannot be read is
/// skipped: nothing tells which invitation it carries.
pub fn unsettled_change(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &str,
    uid: &str,
) -> Result<Option<UnsettledChange>> {
    for row in crate::outbox::undone_rows(store, account)? {
        // A discarded row filed its version locally, where the agenda and
        // the next `SEQUENCE` read it, and stays only to file its copy in
        // the server's Sent folder (`outbox::discard`, PERSO-304).
        if row.is_discarded() {
            continue;
        }
        let stage = match row.state {
            crate::outbox::OutboxState::PendingSend => Unsettled::Queued,
            crate::outbox::OutboxState::SentPendingAppend => Unsettled::Filing,
            crate::outbox::OutboxState::Failed => match &row.envelope {
                Some(envelope) if envelope.outstanding().is_empty() => continue,
                _ if row.may_be_delivered() => Unsettled::Unconfirmed,
                _ => Unsettled::Unsent,
            },
            crate::outbox::OutboxState::Done => continue,
        };
        let Ok(raw) = blobs.read(&row.raw_blob) else {
            continue;
        };
        let Some(parsed) = crate::calendar::itip_of_message(&raw) else {
            continue;
        };
        let same = parsed
            .uid
            .as_deref()
            .is_some_and(|carried| carried.trim() == uid.trim());
        let changes = matches!(parsed.method.as_deref(), Some("REQUEST" | "CANCEL"));
        if same && changes {
            return Ok(Some(UnsettledChange {
                row_id: row.id,
                stage,
                retry_until: row.retry_until(),
                held: crate::outbox::someone_may_hold(&row),
            }));
        }
    }
    Ok(None)
}

/// The messages an update of `invite` sends, in the order they go: the
/// update to every attendee it invites, then, when it drops attendees, a
/// cancellation to those.
///
/// The update goes first because it is the change: one that can reach
/// nobody must cancel nobody, while one the outbox still holds tells the
/// dropped attendees at once. The cancellation is marked as their
/// uninvitation ([`build_uninvite_ics`]), which [`crate::reconcile`] reads
/// on the organizer's own agenda, so it never ends the meeting there, even
/// while the update waits in the outbox and the agenda holds the version
/// it names every attendee of. The cancellation takes
/// `next_sequence` and the update the one above it, so a dropped attendee's
/// copy, at most at `next_sequence - 1`, is cancelled by it, while on the
/// organizer's agenda it is a stale CANCEL below the update's sequence.
pub fn update_messages(
    invite: &OrganizedInvite,
    current: &EventTime,
    patch: &EventPatch,
    next_sequence: u32,
) -> Result<(InviteSpec, Vec<ItipMessage>), String> {
    let InviteUpdate { mut spec, removed } = updated_invite(invite, current, patch, next_sequence)?;
    let dropped = if removed.is_empty() {
        None
    } else {
        spec.sequence = next_sequence.saturating_add(1);
        Some(
            uninvite_message(invite, next_sequence, None, &removed)
                .map_err(|e| format!("{e:#}"))?,
        )
    };
    let ics = build_invite_ics(&spec).map_err(|e| format!("{e:#}"))?;
    let body = spec
        .description
        .clone()
        .unwrap_or_else(|| format!("The invitation to {} was updated.", spec.summary));
    let mut messages = vec![ItipMessage {
        subject: spec.summary.clone(),
        to: Some(spec.attendees.join(", ")),
        cc: None,
        body,
        ics,
    }];
    messages.extend(dropped);
    Ok((spec, messages))
}

/// The cancellation of `invite` at `sequence` an update sends `dropped`, the
/// attendees it no longer invites: of the whole event, marked as their
/// uninvitation ([`build_uninvite_ics`]), or of the occurrence `occurrence`
/// names when only that occurrence drops them.
pub fn uninvite_message(
    invite: &OrganizedInvite,
    sequence: u32,
    occurrence: Option<&icalendar::Property>,
    dropped: &[String],
) -> Result<ItipMessage> {
    let Some(rid) = occurrence else {
        let ics = build_uninvite_ics(invite, sequence, dropped)?;
        return Ok(cancellation(invite.title(), dropped, ics, None, None));
    };
    let ics = build_cancel_ics(invite, sequence, Some(rid), dropped)?;
    let when = crate::calendar::parse_ics(ics.as_bytes()).and_then(|p| p.recurrence_id);
    Ok(cancellation(
        invite.title(),
        dropped,
        ics,
        when.as_deref(),
        None,
    ))
}

/// The cancellation of `invite` at `sequence`, told to every attendee: of
/// the whole event, or of the occurrence `occurrence` names, with the
/// organizer's `comment` after the body's first line.
///
/// An invitation that names nobody but its organizer
/// ([`nobody_invited`]) gets one addressed to the organizer, which is
/// filed in Sent and never submitted (PERSO-389).
pub fn cancel_message(
    invite: &OrganizedInvite,
    sequence: u32,
    occurrence: Option<&icalendar::Property>,
    comment: Option<&str>,
) -> Result<ItipMessage> {
    let ics = build_cancel_ics(invite, sequence, occurrence, &invite.attendees)?;
    // The occurrence as the receive side names it, which is how a person
    // reads it too (`2026-12-21T09:00:00+01:00`).
    let when = match occurrence {
        Some(_) => crate::calendar::parse_ics(ics.as_bytes()).and_then(|p| p.recurrence_id),
        None => None,
    };
    let organizer = [invite.organizer.clone()];
    let to = if nobody_invited(invite) {
        &organizer[..]
    } else {
        &invite.attendees[..]
    };
    Ok(cancellation(
        invite.title(),
        to,
        ics,
        when.as_deref(),
        comment,
    ))
}

/// Whether `invite` names nobody but its organizer, so a change of it has
/// nobody to tell (PERSO-389).
pub fn nobody_invited(invite: &OrganizedInvite) -> bool {
    invite.attendees.is_empty()
}

/// A cancellation message: `Cancelled: <summary>`, the occurrence named on
/// the body's first line when it is one, then the comment.
fn cancellation(
    title: &str,
    attendees: &[String],
    ics: String,
    occurrence: Option<&str>,
    comment: Option<&str>,
) -> ItipMessage {
    let mut body = match occurrence {
        Some(when) => format!("Cancelled: {title}, the occurrence of {when}"),
        None => format!("Cancelled: {title}"),
    };
    if let Some(comment) = comment.map(str::trim).filter(|c| !c.is_empty()) {
        body.push_str("\n\n");
        body.push_str(comment);
    }
    ItipMessage {
        subject: format!("Cancelled: {title}"),
        to: Some(attendees.join(", ")),
        cc: None,
        body,
        ics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An earlier change of an invitation parked with `verdicts`, in a
    /// fresh store: where [`unsettled_change`] says it stands. Queued a day
    /// and a minute ago, so a pass that reached no server parks it, its day
    /// of retries over (PERSO-330).
    fn parked_change(verdicts: crate::outbox::RecipientVerdicts) -> Unsettled {
        change_queued(verdicts, crate::outbox::UNREACHED_RETRY_SECS + 60)
    }

    /// A change queued `ago` seconds ago and submitted once with `verdicts`:
    /// where the next change of its invitation finds it.
    fn change_queued(verdicts: crate::outbox::RecipientVerdicts, ago: i64) -> Unsettled {
        use crate::outbox::{self, SubmitOutcome};
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        let raw = "From: me@example.com\r\nTo: bob@example.com\r\nSubject: Review\r\n\
             Message-ID: <change@example.com>\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/calendar; method=REQUEST; charset=UTF-8\r\n\r\n\
             BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nMETHOD:REQUEST\r\n\
             BEGIN:VEVENT\r\nUID:review@example.com\r\nSEQUENCE:1\r\n\
             DTSTAMP:20240101T120000Z\r\nDTSTART:20240110T090000Z\r\n\
             ORGANIZER:mailto:me@example.com\r\nATTENDEE:mailto:bob@example.com\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = outbox::enqueue(
            &store,
            &blobs,
            "acct",
            None,
            "<change@example.com>",
            raw.as_bytes(),
            &outbox::Envelope {
                from: "me@example.com".into(),
                recipients: vec![("bob@example.com".into(), crate::send::RecipientRole::To)],
                ..Default::default()
            },
        )
        .unwrap();
        store
            .conn()
            .execute(
                "UPDATE outbox SET created = created - ?2 WHERE id = ?1",
                rusqlite::params![id, ago],
            )
            .unwrap();
        outbox::mark_submission_started(&store, id).unwrap();
        outbox::record_submission(&store, &blobs, id, &SubmitOutcome::PerRecipient(verdicts))
            .unwrap();
        let waiting = unsettled_change(&store, &blobs, "acct", "review@example.com")
            .unwrap()
            .expect("the change holds the next one back");
        assert_eq!(waiting.row_id, id);
        waiting.stage
    }

    /// PERSO-330: a parked change that never reached the server is told
    /// apart from one with no verdict, by the outbox's own reading of it.
    #[test]
    fn a_parked_change_that_never_reached_the_server_is_unsent() {
        let pair = |reason: &str| vec![("bob@example.com".to_string(), reason.to_string())];
        assert_eq!(
            parked_change(crate::outbox::RecipientVerdicts {
                unsent: pair("could not connect; nothing was sent"),
                ..Default::default()
            }),
            Unsettled::Unsent
        );
        assert_eq!(
            parked_change(crate::outbox::RecipientVerdicts {
                ambiguous: pair("connection reset after DATA"),
                ..Default::default()
            }),
            Unsettled::Unconfirmed
        );
    }

    /// PERSO-330, decided: within its day a change that never reached the
    /// server is queued, since the drains send it on their own, so the next
    /// change waits for it as for any queued one.
    #[test]
    fn a_change_that_never_reached_the_server_within_its_day_is_queued() {
        assert_eq!(
            change_queued(
                crate::outbox::RecipientVerdicts {
                    unsent: vec![(
                        "bob@example.com".to_string(),
                        "could not connect; nothing was sent".to_string()
                    )],
                    ..Default::default()
                },
                0
            ),
            Unsettled::Queued
        );
    }

    fn account() -> crate::config::AccountConfig {
        crate::config::AccountConfig {
            name: "acct".to_string(),
            default_from: "Me <me@example.com>".to_string(),
            ..Default::default()
        }
    }

    fn request(start: &str) -> InviteRequest {
        InviteRequest {
            to: Some("a@example.com".to_string()),
            subject: Some("Kita closed".to_string()),
            start: Some(start.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn a_new_invitation_mints_a_uid_at_sequence_zero() {
        let plan = plan_invite(&account(), &request("2026-12-24"), None).unwrap();
        assert!(plan.spec.uid.ends_with("@example.com"), "{}", plan.spec.uid);
        assert_eq!(plan.spec.sequence, 0);
        assert!(matches!(plan.spec.span, EventSpan::AllDay { .. }));
    }

    #[test]
    fn an_update_keeps_the_named_uid_and_sequence() {
        let req = InviteRequest {
            sequence: Some(2),
            ..request("2026-12-24")
        };
        let plan = plan_invite(&account(), &req, Some(" earlier@example.com ")).unwrap();
        assert_eq!(plan.spec.uid, "earlier@example.com");
        assert_eq!(plan.spec.sequence, 2);
    }

    #[test]
    fn a_named_uid_must_be_one_non_empty_line() {
        let req = request("2026-12-24");
        let err = |uid: &str| {
            format!(
                "{:#}",
                plan_invite(&account(), &req, Some(uid)).unwrap_err()
            )
        };
        assert_eq!(err("  "), "--uid is empty");
        assert_eq!(err("a\r\nb"), "--uid must be a single line of text");
    }

    /// `mp event create --zone` on an account without a server calendar
    /// (PERSO-437): a wall-clock time is read in the zone named, not in the
    /// process's own.
    #[test]
    fn a_zone_reads_a_wall_clock_time_in_it() {
        let req = InviteRequest {
            duration: Some("1h".to_string()),
            zone: Some("America/New_York".to_string()),
            ..request("2026-07-20T14:00")
        };
        let plan = plan_invite(&account(), &req, None).unwrap();
        let EventSpan::Timed { start, end } = plan.spec.span else {
            panic!("a timed span");
        };
        assert_eq!(start.to_rfc3339(), "2026-07-20T18:00:00+00:00");
        assert_eq!(end.to_rfc3339(), "2026-07-20T19:00:00+00:00");

        let unknown = InviteRequest {
            zone: Some("Mars/Olympus".to_string()),
            ..req
        };
        assert_eq!(
            format!("{:#}", plan_invite(&account(), &unknown, None).unwrap_err()),
            "unknown time zone \"Mars/Olympus\"; use an IANA name like Europe/Berlin"
        );
    }

    /// `--all-day` insists on bare dates, as it does for a server event.
    #[test]
    fn all_day_refuses_a_time() {
        let timed = InviteRequest {
            duration: Some("1h".to_string()),
            all_day: Some(true),
            ..request("2026-07-20T14:00")
        };
        assert_eq!(
            format!("{:#}", plan_invite(&account(), &timed, None).unwrap_err()),
            "An all-day event takes bare dates (2026-11-18), not times"
        );
        let dated = InviteRequest {
            all_day: Some(true),
            ..request("2026-12-24")
        };
        assert!(plan_invite(&account(), &dated, None).is_ok());
    }

    /// The refusals name what `mp event create` and the desktop form call
    /// the fields, not the retired `--invite`.
    #[test]
    fn an_incomplete_invitation_is_refused_in_order() {
        let err =
            |req: &InviteRequest| format!("{:#}", plan_invite(&account(), req, None).unwrap_err());
        assert_eq!(
            err(&InviteRequest::default()),
            "An invitation needs a summary"
        );
        let no_start = InviteRequest {
            subject: Some("Planning".to_string()),
            ..Default::default()
        };
        assert_eq!(err(&no_start), "An invitation needs a start");
        let nobody = InviteRequest {
            to: None,
            ..request("2026-12-24")
        };
        assert_eq!(
            err(&nobody),
            "An invitation by mail needs at least one attendee: --to or --cc"
        );
    }

    #[test]
    fn a_timed_invitation_still_needs_an_end() {
        let err = plan_invite(&account(), &request("2026-12-24T10:00"), None).unwrap_err();
        assert_eq!(format!("{err:#}"), "An invite needs --end or --duration");
    }
}
