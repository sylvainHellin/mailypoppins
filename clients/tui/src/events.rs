//! The daemon's events, applied to the model (P5-U8, #0124).
//!
//! The contract is P5-U7's (`src/tui/events_tests.rs`): [`Incoming`],
//! [`Subscription`], [`Applied`], [`drain`] and [`App::apply_event`], and
//! nothing else. What it replaces is two watcher threads per account and a
//! 100 ms `operation.status` poll per background action: the daemon watches the
//! server now, and it says when something moved.
//!
//! # The four things a client does with an event
//!
//! `docs/daemon-protocol.md` fixes them and this is where the TUI does them.
//! An event above the watermark is applied and moves it; one at or below it is
//! a duplicate the bootstrap snapshot already carries (the daemon queues from
//! the moment a connection registers, which is *before* it captures the
//! snapshot) and is dropped without a word; one from an instance this client
//! never bootstrapped against is refused whatever its number, because revisions
//! are only comparable inside the instance that issued them; and a
//! `state.resync_required` costs a fresh `state.bootstrap` rather than a
//! cleared flag, because a poisoned queue accepts no further domain event.
//!
//! The refusal is sticky. A client that kept applying past an instance change
//! would build a state nothing on the daemon's side corresponds to, so the only
//! way out is [`App::apply_bootstrap`], which is the one place a watermark is
//! set at all.
//!
//! # Why the connection's own state travels on the event channel
//!
//! A daemon killed mid-session and a daemon restarted afterwards are facts the
//! UI has to show, and they arrive where the events arrive: the session thread.
//! Two more variants on one stream keep them ordered against the events around
//! them, where a second channel would let a [`Incoming::Reconnected`] overtake
//! the last event of the dead instance and make the watermark arithmetic
//! disagree with what the client actually saw.
//!
//! # Why the drain's bound is not a new constant
//!
//! An event batch is drained in the same pre-draw pass as a terminal batch and
//! is held to the same [`MAX_COALESCED_EVENTS`] and [`COALESCE_BUDGET`]: a
//! first sync of a large mailbox publishing a row per message may not starve
//! the paint any more than a bracketed paste may.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

use serde_json::json;

use mp_protocol::diagnostic::{CheckStatus, HealthCheck};
use mp_protocol::events::{
    AccountStateChanged, Arrival, MailArrived, MutationsRolledBack, SyncCompleted,
    KIND_ACCOUNT_STATE_CHANGED, KIND_CALENDAR_CHANGED, KIND_CALENDAR_REMINDER,
    KIND_CALENDAR_REMINDERS_CHANGED, KIND_CONTACT_CHANGED, KIND_DAEMON_SHUTTING_DOWN,
    KIND_DIAGNOSTIC_CHECK_CHANGED, KIND_DRAFT_CHANGED, KIND_DRAFT_INVALID, KIND_MAIL_ARRIVED,
    KIND_MESSAGE_BODY_FETCHED, KIND_MUTATIONS_ROLLED_BACK, KIND_NOTE_CHANGED,
    KIND_OPERATION_FINISHED, KIND_SENDER_BLOCKLIST_CHANGED, KIND_SEND_HOLD_CANCELLED,
    KIND_SEND_HOLD_FIRED, KIND_SEND_HOLD_STARTED, KIND_SEND_HOLD_TICK, KIND_SIGNATURE_CHANGED,
    KIND_SIGNATURE_REMOVED, KIND_SYNC_COMPLETED,
};
use mp_protocol::events::{KIND_CONVERSATION_PATCH, KIND_LIST_PATCH};
use mp_protocol::listing::{ConversationPatch, ListPatch};
use mp_protocol::send::HoldStatus;
use mp_protocol::state::Bootstrap;
use mp_protocol::EventEnvelope;

pub use mp_client::events::{Incoming, Subscription};
use mp_client::{Observe, StateTracker};

use super::app::{App, MailboxKind, StatusLevel};
use super::queries::{MessageRowDelta, Queries};
use super::{COALESCE_BUDGET, MAX_COALESCED_EVENTS};

/// The `kind` an invalidation travels as.
const KIND_INVALIDATE: &str = "state.invalidate";

/// The `kind` a resource that is gone travels as.
const KIND_REMOVE: &str = "state.remove";

/// The `kind` one hit of a live `message.search_server` travels as
/// (`LST-08`, #0126).
const KIND_SERVER_SEARCH_HIT: &str = "message.server_hit";

/// What one event did to the model.
#[derive(Debug, PartialEq)]
pub enum Applied {
    /// The open list moved.
    Rows,
    /// A sidebar count moved.
    Counts,
    /// A tick landed: the status line, the account's health mark and the
    /// reload it owes.
    Tick,
    /// New mail arrived (`mail.arrived`, PERSO-186), and this is what it
    /// notified the user about: empty when it notified about nothing, because
    /// another client presents it or `notifications` is off.
    NewMail(Vec<Arrival>),
    /// The operation this client started, by id, finished.
    Operation(String),
    /// An undo-send hold moved, by the operation id it concerned: armed,
    /// ticked, fired or cancelled (`SND-04`, P6-U2).
    Hold(String),
    /// At or below the watermark, so the snapshot already carries it.
    Duplicate,
    /// From an instance this client never bootstrapped against.
    Refused,
    /// A kind no surface of this client reads.
    Ignored,
}

// ---------------------------------------------------------------------------
// The watermark, and the operations this client started
// ---------------------------------------------------------------------------

/// What an [`App`] remembers about the stream it is reading.
///
/// The watermark is `mp_client`'s [`StateTracker`], the one every client
/// shares; what stays here is the TUI's own bookkeeping of the operations it
/// started and the holds it saw end.
#[derive(Debug, Default)]
pub struct EventState {
    /// The instance and the revision this client applies against, `None`
    /// before the first bootstrap. The bootstrap sets it and every applied
    /// event moves it; an event from another instance marks it refused until
    /// the next bootstrap.
    tracker: Option<StateTracker>,
    /// The operations this client started and has not seen finish, by id.
    started: HashMap<String, Awaited>,
    /// The holds this session saw fire or be cancelled, newest last and at
    /// most [`ENDED_HOLDS_CAP`], so a late tick for one cannot re-arm it.
    ended_holds: VecDeque<String>,
    /// Whether the daemon announced its stop (`daemon.shutting_down`), so a
    /// sync of this window that ends cancelled was cut by that stop and not
    /// by a cancel. Cleared by the next bootstrap, which a stopping daemon
    /// refuses, so only the daemon that replaced it clears it.
    daemon_stopping: bool,
}

/// How many ended hold ids [`EventState::ended_holds`] remembers: far more
/// than can be armed inside one window, and a tick trails its end by at most
/// a second.
const ENDED_HOLDS_CAP: usize = 32;

impl EventState {
    /// Remember that the hold `operation` ended, forgetting the oldest one
    /// past the cap.
    fn end_hold(&mut self, operation: &str) {
        if self.ended_holds.iter().any(|id| id == operation) {
            return;
        }
        if self.ended_holds.len() == ENDED_HOLDS_CAP {
            self.ended_holds.pop_front();
        }
        self.ended_holds.push_back(operation.to_string());
    }

    /// Whether the hold `operation` already fired or was cancelled.
    fn hold_ended(&self, operation: &str) -> bool {
        self.ended_holds.iter().any(|id| id == operation)
    }
}

/// The drafts a send this client started is sending, named as the Drafts list
/// names its rows: the account whose list shows them and their `id:`s.
///
/// The list's account and not the sending one: a draft whose `from:` names
/// another account leaves through that account but stays a row of the list
/// it was sent from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SentDrafts {
    pub account: String,
    pub ids: Vec<String>,
}

/// One operation this client is waiting for, and what its result means.
///
/// Kept per id rather than one slot, because a startup auto-fetch runs one per
/// account at once and because an `operation.finished` reaches every
/// bootstrapped connection: an id this table does not hold belongs to another
/// window.
#[derive(Clone, Debug)]
pub enum Awaited {
    /// A quick pass, landing as [`BgResult::Fetch`](super::app::BgResult).
    Quick {
        /// The account it belongs to, for the status line and the health mark.
        account_index: usize,
        /// Its name, which the settled outcome is rendered against.
        account: String,
    },
    /// A full pass, landing as [`BgResult::Sync`](super::app::BgResult).
    Full {
        /// The account it belongs to.
        account_index: usize,
        /// Its name.
        account: String,
    },
    /// `send.draft`, which is the send key's own operation: it settles once
    /// the hold has fired and the message has left.
    Send {
        /// The account the message went out from.
        account_index: usize,
        /// The draft it sends, which its row marks as sending until then.
        drafts: SentDrafts,
    },
    /// `send.approved`.
    SendApproved {
        /// The account whose drafts went.
        account_index: usize,
        /// The approved drafts the list showed when it started.
        drafts: SentDrafts,
    },
    /// `event.respond`, the respond overlay's answer (PERSO-200).
    Rsvp {
        /// The account the reply was sent from.
        account_index: usize,
    },
    /// `event.create`, the event form's create (PERSO-255).
    EventCreate {
        /// Its own id, which keys the form kept while it runs.
        operation_id: String,
    },
    /// `calendar.freebusy`, the event form's availability rows (PERSO-255).
    FreeBusy {
        /// Its own id, which the form's availability waits for.
        operation_id: String,
    },
    /// `event.update`, `event.cancel` or `event.delete` (PERSO-255).
    EventChange {
        /// Its own id, which keys an edit form kept while it runs.
        operation_id: String,
        /// What the status line says once it went through: `Updated
        /// Budget`.
        done: String,
    },
    /// `message.search_server`, the overlay's server leg (`LST-08`, #0126).
    ///
    /// Its hits do not arrive here: they stream as `message.server_hit`
    /// events while it runs, and what settles is the count, the dedup and the
    /// mailboxes that refused.
    ServerSearch {
        /// Matched against `App::server_search_generation`, so a settle for a
        /// search the user has since re-submitted is dropped.
        generation: u64,
    },
    /// `contact.rebuild`, the Contacts view's `r` (#0126).
    ContactRebuild {
        /// The account whose index is being rebuilt, so the settle can refuse
        /// to paint it into another account's view.
        account_index: usize,
    },
    /// `message.fetch`, the overlay's `f` (`LST-09`, #0126).
    SearchHitFetch {
        /// Matched against `App::server_search_generation`.
        generation: u64,
        /// The hit this fetch is about, named by its Message-ID because
        /// indices shift when another hit is archived mid-flight.
        message_id: String,
    },
}

/// Whether one event may be applied, decided before its kind is looked at.
enum Admission {
    Apply,
    Duplicate,
    Refused,
}

impl EventState {
    /// Whether a bootstrap from `instance_id` is a daemon this client has not
    /// adopted, which after the first bootstrap means one that restarted.
    pub(super) fn is_new_instance(&self, instance_id: &str) -> bool {
        match &self.tracker {
            None => true,
            // A refusal forgets the instance, so the next bootstrap starts
            // afresh even when it names the same one.
            Some(tracker) => tracker.instance_changed() || tracker.instance_id() != instance_id,
        }
    }

    /// Adopt an instance and a revision, which only a bootstrap may do.
    ///
    /// A different instance is a daemon that restarted, so everything this
    /// client was waiting for died with it: the table is emptied and its
    /// entries are handed back, to be reported as background work that ended,
    /// or the spinner would run for the rest of the session.
    pub(super) fn watermark(&mut self, instance_id: &str, revision: u64) -> Vec<Awaited> {
        self.daemon_stopping = false;
        let restarted = self.is_new_instance(instance_id);
        match &mut self.tracker {
            Some(tracker) => tracker.rebootstrap(revision, instance_id),
            None => self.tracker = Some(StateTracker::new(revision, instance_id)),
        }
        if !restarted {
            return Vec::new();
        }
        std::mem::take(&mut self.started).into_values().collect()
    }

    /// Whether `event` may be applied, moving the watermark when it may.
    ///
    /// A revision more than one above the watermark is applied: coalescing
    /// merges queued events and the older number never travels, so a jump is
    /// no evidence of a loss (`docs/daemon-protocol.md`).
    fn admit(&mut self, event: &EventEnvelope) -> Admission {
        let Some(tracker) = self.tracker.as_mut() else {
            return Admission::Refused;
        };
        match tracker.observe(event.revision, &event.instance_id) {
            Observe::Apply => Admission::Apply,
            Observe::Duplicate => Admission::Duplicate,
            // Sticky in the tracker: only a fresh bootstrap admits anything
            // again. `Gap` is unreachable, since this client re-bootstraps on
            // a resync rather than poisoning its tracker, and is refused alike.
            Observe::InstanceChanged | Observe::Gap => Admission::Refused,
        }
    }

    /// Whether the daemon announced its stop since the last bootstrap.
    pub(super) fn daemon_stopping(&self) -> bool {
        self.daemon_stopping
    }

    /// Forget every sync this client awaits and hand them back: what a
    /// connection the stopping daemon closed leaves without its end.
    pub(super) fn take_syncs(&mut self) -> Vec<Awaited> {
        let ids: Vec<String> = self
            .started
            .iter()
            .filter(|(_, awaited)| matches!(awaited, Awaited::Quick { .. } | Awaited::Full { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        ids.iter()
            .filter_map(|id| self.started.remove(id))
            .collect()
    }

    /// Remember an operation this client started.
    pub(super) fn started(&mut self, id: String, awaited: Awaited) {
        self.started.insert(id, awaited);
    }

    /// Whether a send this client started and has not seen settle carries
    /// the draft `id` of the Drafts list of `account` (PERSO-442).
    pub(crate) fn sends_draft(&self, account: &str, id: &str) -> bool {
        self.started.values().any(|awaited| match awaited {
            Awaited::Send { drafts, .. } | Awaited::SendApproved { drafts, .. } => {
                drafts.account == account && drafts.ids.iter().any(|sent| sent == id)
            }
            _ => false,
        })
    }

    /// Whether this client still awaits the operation `id`.
    pub(super) fn awaits(&self, id: &str) -> bool {
        self.started.contains_key(id)
    }

    /// The quick and full passes this client started and has not seen
    /// finish, as `(operation id, account)` in id order: what `sx` cancels
    /// (PERSO-321).
    pub(super) fn running_passes(&self) -> Vec<(String, String)> {
        let mut passes: Vec<(String, String)> = self
            .started
            .iter()
            .filter_map(|(id, awaited)| match awaited {
                Awaited::Quick { account, .. } | Awaited::Full { account, .. } => {
                    Some((id.clone(), account.clone()))
                }
                _ => None,
            })
            .collect();
        passes.sort();
        passes
    }

    /// Whether a pass over `account` is one this client asked for.
    fn awaits_a_pass_on(&self, account: &str) -> bool {
        self.started.values().any(|awaited| match awaited {
            Awaited::Quick { account: name, .. } | Awaited::Full { account: name, .. } => {
                name == account
            }
            _ => false,
        })
    }
}

// ---------------------------------------------------------------------------
// One event
// ---------------------------------------------------------------------------

impl App {
    /// Apply one event, or say why it was not applied.
    ///
    /// On [`App`] and not on the drain because applying one event is the
    /// model's business and nothing else's; the drain is the loop's, because it
    /// is bounded and because it re-bootstraps, which needs a door.
    pub fn apply_event(&mut self, event: &EventEnvelope) -> Applied {
        match self.events.admit(event) {
            Admission::Refused => {
                log::debug!(
                    "[events] refused a {} from {}: this client bootstrapped against another \
                     instance",
                    event.kind,
                    event.instance_id
                );
                Applied::Refused
            }
            Admission::Duplicate => Applied::Duplicate,
            Admission::Apply => {
                let applied = self.apply_admitted(event);
                // Whatever may have changed a conversation empties the flat
                // list's positions, so no count outlives it (PERSO-429).
                if matches!(
                    applied,
                    Applied::Rows | Applied::Tick | Applied::NewMail(_) | Applied::Operation(_)
                ) {
                    self.thread_positions.clear();
                }
                applied
            }
        }
    }

    /// One event whose instance and revision have already been checked.
    fn apply_admitted(&mut self, event: &EventEnvelope) -> Applied {
        match event.kind.as_str() {
            KIND_SYNC_COMPLETED => self.apply_tick(event),
            KIND_MUTATIONS_ROLLED_BACK => self.apply_rollback(event),
            KIND_OPERATION_FINISHED => self.apply_finished(event),
            KIND_SEND_HOLD_STARTED
            | KIND_SEND_HOLD_TICK
            | KIND_SEND_HOLD_FIRED
            | KIND_SEND_HOLD_CANCELLED => self.apply_hold(event),
            KIND_DAEMON_SHUTTING_DOWN => self.apply_shutting_down(),
            KIND_ACCOUNT_STATE_CHANGED => self.apply_account_state(event),
            KIND_DIAGNOSTIC_CHECK_CHANGED => {
                // A payload that is not a check is skipped rather than rendered
                // as a line of JSON: the kind promises one, and a daemon that
                // sent something else is one this client does not understand.
                match serde_json::from_value::<HealthCheck>(event.payload.clone()) {
                    Ok(check) => {
                        land_check(self, &check);
                        self.on_account_check(&check.name);
                    }
                    Err(e) => log::warn!("[events] a check_changed payload is not a check: {e}"),
                }
                Applied::Ignored
            }
            // One hit of the search this overlay is showing, appended as it
            // arrives. `Ignored` because it reloads nothing and refetches
            // nothing, which is what that variant promises the drain: the
            // overlay is not a held listing and owes no `message.list`.
            KIND_SERVER_SEARCH_HIT => {
                super::bg::apply_server_hit(self, &event.payload);
                Applied::Ignored
            }
            // An account's outbox counts moved: its drains sent, parked or
            // filed a row on their own. The TUI lists no outbox, so the one
            // thing it reads it for is a row the drains stopped retrying
            // (PERSO-330), said on the status line; nothing is reloaded.
            KIND_INVALIDATE if outbox_resource_account(event).is_some() => {
                if let Some(account) = outbox_resource_account(event) {
                    self.tell_retry_stops(account);
                }
                Applied::Ignored
            }
            // The counts scope is the sidebar's and not the flat list's: a
            // hundred count changes for one mailbox may not each refetch the
            // open list, which is why `MessageRowDelta::decode` returns `None`
            // for it. A conversation list is the exception, re-streamed
            // coalesced (see `apply_counts`).
            KIND_INVALIDATE if event.payload["scope"]["query"] == json!("counts") => {
                self.apply_counts(event)
            }
            // A draft was written, rewritten or removed behind this client's
            // back (P5-U10d, #0126): by `$EDITOR`, by an agent, by another
            // window or by the daemon itself. This is where the one-second
            // fingerprint poll of the active account's drafts directory went.
            KIND_DRAFT_CHANGED | KIND_DRAFT_INVALID => {
                self.apply_draft_change(event.payload["account"].as_str())
            }
            // A mailbox the server stopped listing (#0141): the recount reads
            // the hierarchy that no longer has it.
            KIND_REMOVE
                if event.payload["resource"]
                    .as_str()
                    .is_some_and(|resource| resource.starts_with("mailbox:")) =>
            {
                self.apply_counts(event)
            }
            KIND_REMOVE if draft_resource_account(event).is_some() => {
                self.apply_draft_change(draft_resource_account(event))
            }
            // A signature file was written, created, deleted or renamed away,
            // here or in another client: an open signatures overlay asks the
            // daemon for its listing again. Nothing else holds a signature.
            KIND_SIGNATURE_CHANGED | KIND_SIGNATURE_REMOVED => {
                self.refresh_signatures_overlay();
                Applied::Ignored
            }
            // The blocked senders changed, here or in another client
            // (PERSO-261): the payload is the whole list, which an open
            // blocked-senders overlay takes as it is. The mail a block moved
            // arrives as a `state.remove` of each row it took out of the
            // Inbox and an invalidate of the Junk listing (PERSO-286), which
            // the row deltas below fold, in the TUI that blocked as in any
            // other.
            KIND_SENDER_BLOCKLIST_CHANGED => {
                match serde_json::from_value::<mp_protocol::sender::BlockedSenders>(
                    event.payload.clone(),
                ) {
                    Ok(listed) => self.apply_blocklist(listed.entries),
                    Err(e) => log::warn!("[events] a blocklist_changed payload is not a list: {e}"),
                }
                Applied::Ignored
            }
            // A note was set, closed, handed off or cleared, here, in another
            // client or by the agent's `mp notes done` (PERSO-315): the
            // payload is every note, which the rows' glyphs, an open notes
            // list and the reading pane's band follow.
            KIND_NOTE_CHANGED => {
                match serde_json::from_value::<mp_protocol::note::NoteListing>(
                    event.payload.clone(),
                ) {
                    Ok(listed) => {
                        if self.apply_notes(listed.notes) {
                            return Applied::Rows;
                        }
                    }
                    Err(e) => log::warn!("[events] a note.changed payload is not a list: {e}"),
                }
                Applied::Ignored
            }
            // The active account's contact index was written (a rebuild, a
            // sync's or a send's bump, from any client): the contacts view
            // reads it again, now if it is showing, else on its next show.
            KIND_CONTACT_CHANGED => {
                if event.payload["account"].as_str() == Some(self.account_config.name.as_str()) {
                    self.reload_contacts();
                }
                Applied::Ignored
            }
            // An account's calendar moved (a sync, an answer, a visibility
            // change, from any client, PERSO-200): the Calendar view shows
            // every account, so it reads its days again whichever it was.
            KIND_CALENDAR_CHANGED => {
                self.on_calendar_changed();
                Applied::Ignored
            }
            // New mail the daemon judged worth a notification (PERSO-186):
            // raised when this TUI presents it. The list itself moved with
            // the tick that brought the mail in.
            KIND_MAIL_ARRIVED => self.apply_mail_arrived(&event.payload),
            // A reminder fell due (PERSO-255): the status line, the list the
            // hint bar counts, and the notification when this TUI presents.
            KIND_CALENDAR_REMINDER => {
                self.on_reminder_fired(&event.payload);
                Applied::Ignored
            }
            // A reminder was dismissed or snoozed, here or in another client,
            // or stopped reminding: the list is read again.
            KIND_CALENDAR_REMINDERS_CHANGED => {
                self.reload_reminders();
                Applied::Ignored
            }
            // The daemon's fetch of an evicted body is over (PERSO-205): a
            // preview showing its "being fetched" line reads the row again.
            KIND_MESSAGE_BODY_FETCHED => {
                if let (Some(account), Some(row_id)) = (
                    event.payload["account"].as_str(),
                    event.payload["row_id"].as_i64(),
                ) {
                    self.on_body_fetched(account, row_id);
                }
                Applied::Ignored
            }
            // The change itself, folded into the open list when the daemon
            // promised every change of it arrives so (T3). Without that
            // promise, or with a payload this build cannot read, the kind is
            // ignored as it was before.
            KIND_LIST_PATCH => match serde_json::from_value::<ListPatch>(event.payload.clone()) {
                Ok(patch) if self.apply_list_patch(&patch) => Applied::Rows,
                _ => Applied::Ignored,
            },
            KIND_CONVERSATION_PATCH => {
                match serde_json::from_value::<ConversationPatch>(event.payload.clone()) {
                    Ok(patch) if self.apply_conversation_patch(&patch) => Applied::Rows,
                    _ => Applied::Ignored,
                }
            }
            _ => match MessageRowDelta::decode(event) {
                // The patch of the same change already edited the list (T3);
                // a search hit the removal names still goes.
                Some(delta) if self.patch_covers_event(event, &delta) => {
                    if let MessageRowDelta::Remove {
                        account,
                        mailbox,
                        uid,
                    } = &delta
                    {
                        super::bg::drop_removed_hit(self, account, mailbox, *uid);
                    }
                    Applied::Rows
                }
                Some(delta) => {
                    super::bg::apply_row_delta(self, &delta);
                    Applied::Rows
                }
                // A kind this client has no surface for is ignored rather than
                // guessed at: treating an unknown kind as a reason to reload
                // would turn every future protocol addition into a refetch
                // storm.
                None => Applied::Ignored,
            },
        }
    }

    /// A finished tick: the status line, the account's health mark and the
    /// refresh the rows owe. New mail is not the tick's to notify: the daemon
    /// announces it as `mail.arrived` once its judges are done with it.
    ///
    /// A pass *this* client asked for is not landed here. Its
    /// `operation.finished` says the same thing to the one client that wants
    /// it, and the daemon publishes the tick to everyone first, so landing
    /// both would reload twice.
    fn apply_tick(&mut self, event: &EventEnvelope) -> Applied {
        let outcome: SyncCompleted = match serde_json::from_value(event.payload.clone()) {
            Ok(outcome) => outcome,
            Err(e) => {
                log::warn!("[events] a sync.completed did not decode: {e}");
                return Applied::Ignored;
            }
        };
        let Some(index) = self.account_index(&outcome.account) else {
            return Applied::Ignored;
        };
        // The list of messages given up on (PERSO-334) is the account's, not
        // the pass's: it lands whoever asked for the pass, and a failed tick
        // says nothing about it.
        if outcome.error.is_none() {
            self.accounts[index].given_up = outcome.given_up.clone();
        }
        if self.events.awaits_a_pass_on(&outcome.account) {
            return Applied::Ignored;
        }
        let result = match &outcome.error {
            Some(error) => Err(error.clone()),
            None => Ok(mp_client::format::sync_status_line(&outcome)),
        };
        super::bg::land_sync(self, index, result, outcome.failed_mutations);
        Applied::Tick
    }

    /// `mail.arrived` (PERSO-186): one notification for the account's new
    /// mail, raised when the daemon names this TUI's connection as the
    /// presenter and `notifications = true` in `config.toml`; the daemon has
    /// already decided which mail deserves it.
    fn apply_mail_arrived(&mut self, payload: &serde_json::Value) -> Applied {
        let arrived: MailArrived = match serde_json::from_value(payload.clone()) {
            Ok(arrived) => arrived,
            Err(e) => {
                log::warn!("[events] a mail.arrived did not decode: {e}");
                return Applied::Ignored;
            }
        };
        let presenting =
            self.connection.is_some() && arrived.presenter_connection == self.connection;
        if !(presenting && self.global_config.notifications) {
            return Applied::NewMail(Vec::new());
        }
        mp_core::notify::notify_new_mail(&arrived.account, &arrived.arrivals);
        Applied::NewMail(arrived.arrivals)
    }

    /// A drain outside a tick rolled queued mutations back (#0133): the
    /// warning and the reload a tick's `failed_mutations` earns, without the
    /// sync-health mark, because no sync ran.
    fn apply_rollback(&mut self, event: &EventEnvelope) -> Applied {
        let outcome: MutationsRolledBack = match serde_json::from_value(event.payload.clone()) {
            Ok(outcome) => outcome,
            Err(e) => {
                log::warn!("[events] a mutations.rolled_back did not decode: {e}");
                return Applied::Ignored;
            }
        };
        let Some(index) = self.account_index(&outcome.account) else {
            return Applied::Ignored;
        };
        super::bg::land_rollback(self, index, outcome.failed);
        Applied::Rows
    }

    /// An operation finished. This client's own land where its poll's answer
    /// landed; another window's are ignored, because a line about a pass the
    /// user did not ask *this* client for has no business on its status line.
    fn apply_finished(&mut self, event: &EventEnvelope) -> Applied {
        let Some(id) = event.payload["operation_id"].as_str() else {
            return Applied::Ignored;
        };
        let Some(awaited) = self.events.started.remove(id) else {
            return Applied::Ignored;
        };
        let id = id.to_string();
        // The same handler the polled answer posted into, so every line, every
        // health mark and every refresh is the one that path produced.
        super::bg::handle_bg_result(
            self,
            super::commands::settled_in(&awaited, &event.payload, self.events.daemon_stopping()),
        );
        Applied::Operation(id)
    }

    /// Land one awaited operation from its `operation.status` answer, the way
    /// its `operation.finished` would have landed (#0121).
    ///
    /// The status object carries `state`, `result` and `error` under the
    /// names the finished event uses, so [`super::commands::settled`] reads
    /// either. A `queued` or `running` operation stays awaited: this client
    /// registered for events before the snapshot, so its finish is still on
    /// its way. A cancelled send answers the line the hold's own cancel shows,
    /// as [`App::apply_hold`] does, rather than an error about a cancel.
    fn settle_from_status(&mut self, id: &str, status: &serde_json::Value) {
        if !matches!(
            status["state"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        ) {
            return;
        }
        let Some(awaited) = self.events.started.remove(id) else {
            return;
        };
        if matches!(awaited, Awaited::Send { .. }) && status["state"] == json!("cancelled") {
            self.bg_count = self.bg_count.saturating_sub(1);
            self.set_status_level(
                "Send cancelled; the draft is untouched".to_string(),
                StatusLevel::Info,
            );
            return;
        }
        super::bg::handle_bg_result(
            self,
            super::commands::settled_in(&awaited, status, self.events.daemon_stopping()),
        );
    }

    /// An undo-send hold moved: the countdown, and the two sentences that end
    /// it (`SND-04`, P6-U2).
    ///
    /// The three lines are the ones the TUI has shown since #0090, and the
    /// only thing that changed is the number: today's line was written once at
    /// arm time and stood still, because nothing in the client counted down.
    /// The client still counts nothing -- it renders the daemon's own
    /// remainder, because a countdown computed from a local clock drifts
    /// against the timer that owns the hold and two windows would then
    /// disagree about one send.
    ///
    /// A hold another client armed is applied here too: either window may
    /// cancel it, so a client that ignored one would show an empty status line
    /// beside a `u` that stops something invisible.
    ///
    /// Two holds can be armed at once (a second send inside the first one's
    /// window), so each event updates or removes only its own entry of
    /// [`App::holds`], and [`App::hold`] is the newest one still armed.
    fn apply_hold(&mut self, event: &EventEnvelope) -> Applied {
        let status: HoldStatus = match serde_json::from_value(event.payload.clone()) {
            Ok(status) => status,
            Err(e) => {
                log::warn!("[events] a {} did not decode: {e}", event.kind);
                return Applied::Ignored;
            }
        };
        let operation = status.operation_id.clone();
        let known = self
            .holds
            .iter()
            .position(|hold| hold.operation_id == operation);
        match event.kind.as_str() {
            // A tick that trails the fire or cancel of its own hold (they
            // are published from two tasks) must not bring it back.
            KIND_SEND_HOLD_TICK if known.is_none() && self.events.hold_ended(&operation) => {
                return Applied::Ignored;
            }
            KIND_SEND_HOLD_STARTED | KIND_SEND_HOLD_TICK => {
                let remaining = status.remaining_secs;
                match known {
                    Some(index) => self.holds[index] = status,
                    // A start is the newest hold by definition.
                    None if event.kind == KIND_SEND_HOLD_STARTED => self.holds.push(status),
                    // A tick for a hold this client never saw start (it
                    // bootstrapped mid-window) goes where its deadline puts
                    // it, so it does not jump ahead of a hold armed later.
                    None => {
                        let index = self
                            .holds
                            .iter()
                            .position(|hold| hold.fires_at > status.fires_at)
                            .unwrap_or(self.holds.len());
                        self.holds.insert(index, status);
                    }
                }
                // The line shows the hold `U` would cancel; another hold's
                // tick must not put its countdown beside that key.
                let current = self.holds.last().map(|hold| hold.operation_id.as_str());
                if current == Some(operation.as_str()) {
                    self.set_status_level(
                        format!("Sending in {remaining}s (press U to undo)"),
                        StatusLevel::Progress,
                    );
                }
            }
            KIND_SEND_HOLD_FIRED => {
                self.events.end_hold(&operation);
                if let Some(index) = known {
                    self.holds.remove(index);
                }
                self.set_status_level("Sending...".to_string(), StatusLevel::Progress);
            }
            _ => {
                self.events.end_hold(&operation);
                if let Some(index) = known {
                    self.holds.remove(index);
                }
                // The operation the send answered with is settled as cancelled
                // and its `operation.finished` is on its way. This client is
                // done with it here: landing that finish too would follow the
                // sentence the user asked for with an error about an operation
                // they cancelled on purpose.
                if self.events.started.remove(&operation).is_some() {
                    self.bg_count = self.bg_count.saturating_sub(1);
                }
                self.set_status_level(
                    "Send cancelled; the draft is untouched".to_string(),
                    StatusLevel::Info,
                );
            }
        }
        self.hold = self.holds.last().cloned();
        Applied::Hold(operation)
    }

    /// The line of each of `awaited`'s syncs that the daemon's announced stop
    /// left without its end, the words `mp sync` and the desktop use.
    pub(super) fn say_syncs_cut_by_the_stop(&mut self, awaited: &[Awaited]) {
        for awaited in awaited {
            if let Awaited::Quick { account, .. } | Awaited::Full { account, .. } = awaited {
                self.set_status_level(
                    mp_client::format::sync_cut_by_shutdown_line(account),
                    StatusLevel::Warning,
                );
            }
        }
    }

    /// The line of each of `awaited`'s syncs whose daemon died without
    /// announcing its stop, found gone by the next daemon's snapshot.
    ///
    /// The desktop's words (`clients/desktop/src/app/pending.ts` with the
    /// reason `clients/desktop/src-tauri/src/session.rs` gives a restarted
    /// daemon), kept as a second string since the desktop builds its own in
    /// TypeScript; `sync_cancel_tests.rs` pins this one.
    pub(super) fn say_syncs_dropped(&mut self, awaited: &[Awaited]) {
        for awaited in awaited {
            if let Awaited::Quick { account, .. } | Awaited::Full { account, .. } = awaited {
                self.set_status_level(
                    format!("Sync of {account} was dropped: the daemon restarted"),
                    StatusLevel::Error,
                );
            }
        }
    }

    /// The daemon is going away (P6-U4).
    ///
    /// One status line and nothing else. The socket closes a moment later, and
    /// [`Incoming::Disconnected`] and the reconnect loop in
    /// [`super::session`] take it from there with the sentence they already
    /// show; what this adds is the second of warning between "the daemon
    /// decided to leave" and "the daemon is unreachable", which is the
    /// difference between an orderly stop and a crash.
    ///
    /// [`Applied::Ignored`] rather than a variant of its own: the five the
    /// P5-U7 contract fixes are the whole of that enum, and a sixth would be a
    /// contract change for a line the drain does not branch on. Nothing is
    /// reloaded and nothing is refetched, which is what `Ignored` promises a
    /// caller.
    fn apply_shutting_down(&mut self) -> Applied {
        self.events.daemon_stopping = true;
        self.set_status_level("Daemon stopping".to_string(), StatusLevel::Warning);
        Applied::Ignored
    }

    /// An account's runtime moved: `blocked` marks it for the account picker
    /// and `ready` clears the mark, the desktop's `runtime_state` patch.
    ///
    /// `ready` also ends the account's `opening` and reads its counts again,
    /// the desktop's `staleMailboxes`, and the active account reloads its open
    /// mailbox, the desktop's `staleListIf`, and its contacts, the desktop's
    /// `staleContacts`; a loaded calendar is read again, the desktop's
    /// `staleInvitations`, since the daemon left an opening account out of it. A resync bootstrap that caught
    /// the runtime opening (a daemon restart) sets `opening`, and the startup
    /// open that would clear it ran long ago, so this event is the only thing
    /// left that tells the client the account serves. It asks the account's
    /// `account.credentials` again too, which a sign-in may have changed.
    ///
    /// Any other state is [`Applied::Ignored`] for the reason
    /// [`Self::apply_shutting_down`] gives: nothing is reloaded and nothing is
    /// refetched, and the drain repaints for any event it handled.
    fn apply_account_state(&mut self, event: &EventEnvelope) -> Applied {
        let change: AccountStateChanged = match serde_json::from_value(event.payload.clone()) {
            Ok(change) => change,
            Err(e) => {
                log::warn!("[events] an account.state_changed did not decode: {e}");
                return Applied::Ignored;
            }
        };
        let Some(index) = self.account_index(&change.account) else {
            return Applied::Ignored;
        };
        self.accounts[index].blocked = change.state == mp_protocol::state::AccountState::Blocked;
        if !change.state.is_ready() {
            return Applied::Ignored;
        }
        self.accounts[index].opening = false;
        // A sign-in again ends in `ready`, and may have granted the calendar
        // scope the re-login banner asks for (PERSO-200).
        self.refresh_credentials(index);
        // The calendar shows every account, and the daemon answered it
        // without an account still opening its store (PERSO-109).
        self.rebuild_calendar_if_loaded();
        if index == self.active_account {
            self.recount_all_mailboxes();
            self.accounts[index].mailbox_counts = self.mailbox_counts.clone();
            self.accounts[index].mailbox_unread = self.mailbox_unread.clone();
            self.reload_current_mailbox();
            // The contacts the Contacts view or a compose wizard did not ask
            // for while the account was opening.
            self.reload_contacts();
            return Applied::Rows;
        }
        let account = &self.accounts[index];
        let counts = match self.queries() {
            Some(queries) => super::queries::mailbox_counts(
                queries,
                &account.account_config.name,
                &account.mailboxes,
            ),
            None => Err(anyhow::anyhow!("no daemon session")),
        };
        match counts {
            Ok(counts) => {
                self.accounts[index].mailbox_counts = counts.totals;
                self.accounts[index].mailbox_unread = counts.unread;
            }
            Err(e) => log::warn!(
                "[queries] recounting the mailboxes of {}: {e:#}",
                change.account
            ),
        }
        Applied::Counts
    }

    /// A draft of `account` was written, rewritten or removed, so the Drafts
    /// listing and the sidebar count are read again from the daemon (#0126).
    ///
    /// Exactly what the drafts poll did on a changed fingerprint, minus the
    /// `store::drafts::refresh_account` that came first: the daemon's watcher
    /// is what noticed, `draft.list` answers from a fresh directory scan and
    /// `mailbox.list` refreshes the index it counts from, so there is no local
    /// index left for this client to put back in step.
    ///
    /// Only the active account, as the poll was: it scanned one directory, and
    /// the sidebar it feeds is the active account's. A draft written into an
    /// account nobody is looking at drops that account's cached lists, which
    /// the switch to it then reads again.
    fn apply_draft_change(&mut self, account: Option<&str>) -> Applied {
        if account != Some(self.account_config.name.as_str()) {
            let named = self
                .accounts
                .iter()
                .position(|acct| account == Some(acct.account_config.name.as_str()));
            if let Some(idx) = named {
                self.invalidate_all_caches_on(idx);
            }
            return Applied::Ignored;
        }
        let Some(idx) = self.find_mailbox_by_kind(MailboxKind::Drafts) else {
            return Applied::Ignored;
        };
        self.invalidate_cache_idx(idx);
        let mut reloaded = self.active_mailbox == idx;
        if reloaded {
            self.reload_current_mailbox();
        } else if self.conversation_mode() {
            // A draft joins the conversation it answers (#0142): its marker
            // and its member row move with it, so the list re-streams.
            self.request_restream();
            reloaded = true;
        }
        self.recount_all_mailboxes();
        if reloaded {
            Applied::Rows
        } else {
            Applied::Counts
        }
    }

    /// A mailbox's counts moved, so the sidebar is read again from the daemon.
    ///
    /// One `mailbox.list` for the account, not one per mailbox: the answer
    /// carries every count, and the events coalesce by resource so a tick that
    /// touched four mailboxes costs four cheap reads of one small answer.
    ///
    /// In conversation mode it also re-streams the open list, coalesced
    /// (#0142). The daemon publishes no `message.row` for a message change:
    /// an ingest, a flag pass or a flag mutation reaches a client as this
    /// counts invalidate of the mailbox it touched (a move also as the row
    /// removal and listing invalidate PERSO-286 added), and a conversation listed in the
    /// inbox moves when a reply lands in Sent, so any mailbox of the account
    /// counts. The flat list keeps the rule `MessageRowDelta::decode` states,
    /// since it folds the row events it does get.
    fn apply_counts(&mut self, event: &EventEnvelope) -> Applied {
        let account = event.payload["resource"]
            .as_str()
            .and_then(|resource| resource.strip_prefix("mailbox:"))
            .and_then(|rest| rest.split_once('/'))
            .map(|(account, _)| account.to_string());
        if account.as_deref() != Some(self.account_config.name.as_str()) {
            return Applied::Counts;
        }
        self.recount_all_mailboxes();
        // A daemon that patches every change of the list leaves nothing to
        // re-stream (T3).
        if self.conversation_mode() && !self.open_list_patched() {
            self.request_restream();
            return Applied::Rows;
        }
        Applied::Counts
    }

    /// Say what became of each row of `account`'s outbox the user has to be
    /// told of, once per session: a row withdrawn unsent, or sent as it was,
    /// because its draft was edited meanwhile, and a row the drains parked once they
    /// stopped retrying it, a day after it was queued without reaching the
    /// server (PERSO-330), once per session, in the words and with the
    /// command `mp outbox list` names it with: the desktop says it from the
    /// same listing on the same invalidation, and a bootstrap that counts a
    /// failed row asks it too. A listing the daemon refuses says nothing,
    /// and the next move of the counts reads it again.
    pub(crate) fn tell_retry_stops(&mut self, account: &str) {
        let listing = match self
            .daemon_call("send.outbox_list", json!({ "account": account }))
            .and_then(|answer| {
                serde_json::from_value::<mp_protocol::send::OutboxListing>(answer)
                    .map_err(|e| format!("reading send.outbox_list: {e}"))
            }) {
            Ok(listing) => listing,
            Err(e) => {
                log::warn!("[events] the outbox of {account} could not be read: {e}");
                return;
            }
        };
        for row in listing.rows {
            if let Some(notice) = mp_client::format::outbox_draft_notice(account, &row) {
                if self.draft_notes_told.insert((account.to_string(), row.id)) {
                    self.set_status_level(notice, StatusLevel::Error);
                }
                continue;
            }
            let parked = row.retry_stopped && row.state == "failed" && !row.discarded;
            if parked && self.retry_stops_told.insert((account.to_string(), row.id)) {
                self.set_status_level(
                    mp_client::format::outbox_retry_stopped_notice(account, &row),
                    StatusLevel::Error,
                );
            }
        }
    }

    /// The index of a configured account by name.
    fn account_index(&self, account: &str) -> Option<usize> {
        self.accounts
            .iter()
            .position(|state| state.account_config.name == account)
    }

    /// The daemon's fetch of the evicted body of `row_id` of `account` is
    /// over, stored or failed (PERSO-205): the preview memo lets go of that
    /// row's "being fetched" line, so the next frame's `message.get` shows
    /// the body or the reason it could not be had. A preview on another row
    /// keeps what it shows.
    pub fn on_body_fetched(&mut self, account: &str, row_id: i64) {
        if account == self.account_config.name {
            self.preview_body
                .forget_message(self.active_account, row_id);
        }
    }
}

/// One `diagnostic.check_changed` payload, landed in the activity ring (P6-U8).
///
/// One entry, `"{name}: {detail}"` (`"{account}: {detail}"` for a
/// `calendar:<account>` check), at the level the status maps to, and
/// nothing else. `status_message` is deliberately **not** set: a check the user
/// did not ask about may not overwrite the sentence his own last action put on
/// the status line, which is why `apply_event` answers [`Applied::Ignored`] for
/// it - the drain does not branch on this, nothing is reloaded and nothing is
/// refetched, which is exactly what `Ignored` promises a caller.
///
/// Free rather than a method on [`App`] because [`App::apply_bootstrap`] lands
/// the snapshot's array through the same reading, and two copies of it would
/// eventually be two readings. Both carriers are typed as [`HealthCheck`], so a
/// payload that is not a check never reaches this.
///
/// It also keeps [`App::held_checks`]: a check that is not ok is held under its
/// name, and an ok one lets go of it.
pub(super) fn land_check(app: &mut App, check: &HealthCheck) {
    if check.status == CheckStatus::Ok {
        app.held_checks.remove(&check.name);
    } else {
        app.held_checks
            .insert(check.name.clone(), (check.status, check.detail.clone()));
    }
    let level = match check.status {
        CheckStatus::Warn => StatusLevel::Warning,
        CheckStatus::Fail => StatusLevel::Error,
        // A check that recovered says so, because a warning nobody saw clear is
        // a warning the user keeps believing.
        CheckStatus::Ok => StatusLevel::Success,
    };
    // `calendar:<account>`'s detail already says it is the calendar, so its
    // line opens on the account alone (PERSO-200).
    let subject = check.name.strip_prefix("calendar:").unwrap_or(&check.name);
    app.push_status(format!("{subject}: {}", check.detail), level);
}

/// The account of an `outbox:<account>` resource, or `None` for a resource
/// that names something else.
fn outbox_resource_account(event: &EventEnvelope) -> Option<&str> {
    event.payload["resource"].as_str()?.strip_prefix("outbox:")
}

/// The account of a `draft:<account>/<id>` resource, or `None` for a resource
/// that names something else.
fn draft_resource_account(event: &EventEnvelope) -> Option<&str> {
    mp_client::queries::draft_resource_account(event.payload["resource"].as_str()?)
}

// ---------------------------------------------------------------------------
// The pre-draw drain
// ---------------------------------------------------------------------------

/// Drain what the session thread has posted, bounded twice, and answer how
/// many items were taken.
///
/// The door is an argument rather than read off `app.session` for the reason
/// `commands::dispatch` takes one: this needs `&mut App`, and a borrow of the
/// session inside it would collide. An empty stream costs one `try_recv` and
/// nothing else, because this runs on every loop iteration.
pub fn drain(app: &mut App, door: &dyn Queries, events: &Subscription) -> usize {
    let started = Instant::now();
    let mut handled = 0usize;
    while handled < MAX_COALESCED_EVENTS {
        match events.try_recv() {
            Ok(incoming) => {
                handle(app, door, incoming);
                handled += 1;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
        if started.elapsed() >= COALESCE_BUDGET {
            break;
        }
    }
    handled
}

/// One item off the stream.
fn handle(app: &mut App, door: &dyn Queries, incoming: Incoming) {
    match incoming {
        Incoming::Event(event) => {
            app.apply_event(&event);
        }
        Incoming::Resync {
            instance_id,
            reason,
        } => {
            log::info!("[events] {instance_id} asked for a resync: {reason}");
            rebootstrap(app, door);
            orphan_event_forms(app);
        }
        Incoming::Reconnected { instance_id } => {
            log::info!("[events] reconnected to {instance_id}");
            app.set_status("Reconnected to the daemon".to_string());
            // The instance and the revision come from the bootstrap's answer
            // rather than from this notice: the notice is the client's guess,
            // the answer is the daemon's word.
            rebootstrap(app, door);
            orphan_event_forms(app);
        }
        Incoming::Disconnected { reason } => {
            log::warn!("[events] the daemon session was lost: {reason}");
            app.set_status_level(
                "The daemon is not reachable; reconnecting...".to_string(),
                StatusLevel::Warning,
            );
            // A daemon that announced its stop and closed the connection took
            // the ends of this client's syncs with it: they were cut short by
            // that stop, which is said now, as `mp sync` says it, whether or
            // not a daemon comes back, and once, since they are no longer
            // awaited when the next daemon's snapshot lands. The desktop says
            // the same line later, when it reconnects to the next daemon and
            // its Rust layer drops the syncs it still awaited.
            if app.events.daemon_stopping() {
                let syncs = app.events.take_syncs();
                app.bg_count = app.bg_count.saturating_sub(syncs.len());
                app.say_syncs_cut_by_the_stop(&syncs);
            }
        }
    }
}

/// Reopen every event form whose create this client no longer awaits: its
/// daemon restarted, or forgot the operation, before it settled, so nobody
/// knows whether the event exists. The form keeps its transaction id, so
/// `Enter` retries it and the server makes the event at most once. An edit
/// form comes back the same way; its change sets fields to values, so
/// sending it again is safe. A cancel's or a delete's confirmation asks
/// again with its comment: the daemon counts a repeat of one that went
/// through as done.
fn orphan_event_forms(app: &mut App) {
    let mut gone: Vec<String> = app
        .calendar_view
        .pending_forms
        .keys()
        .filter(|id| !app.events.awaits(id))
        .cloned()
        .collect();
    gone.sort();
    for id in gone {
        if let Some(form) = app.calendar_view.pending_forms.remove(&id) {
            let why = if form.editing.is_some() {
                "The daemon restarted before the change was confirmed; Enter sends it again"
            } else {
                "The daemon restarted before the event was confirmed; Enter retries with the \
                 same transaction id, which creates it at most once"
            };
            app.reopen_event_form(form, why.to_string());
        }
    }
    let mut gone: Vec<String> = app
        .calendar_view
        .pending_removals
        .keys()
        .filter(|id| !app.events.awaits(id))
        .cloned()
        .collect();
    gone.sort();
    for id in gone {
        if let Some(removal) = app.calendar_view.pending_removals.remove(&id) {
            app.reopen_event_remove(
                removal,
                "The daemon restarted before it was confirmed; confirming again is safe, and \
                 counts as done if it went through"
                    .to_string(),
            );
        }
    }
}

/// Ask for the whole state again and apply it.
///
/// The one answer to a poisoned stream and to a daemon that is not the one this
/// client bootstrapped against. A failure is logged and left for the next
/// notice: a client with no snapshot refuses every event it is sent, which is
/// visible without being fatal.
///
/// Through [`App::apply_resync_bootstrap`] rather than `apply_bootstrap`: the
/// events this client missed are the ones that would have corrected an already
/// opened account, and the watermark this call sets puts them out of reach, so
/// the snapshot has to land over every account and the open mailbox has to be
/// reloaded.
fn rebootstrap(app: &mut App, door: &dyn Queries) {
    let landed = match door.call("state.bootstrap", json!({})) {
        Ok(answer) => match serde_json::from_value::<Bootstrap>(answer) {
            Ok(bootstrap) => {
                log::info!(
                    "[events] re-bootstrapped at revision {} against {}",
                    bootstrap.revision,
                    bootstrap.instance_id
                );
                // The snapshot carries the daemon's holds, so this one call
                // also replaces any the client kept from before the gap.
                app.apply_resync_bootstrap(&bootstrap);
                true
            }
            Err(e) => {
                log::warn!("[events] the bootstrap did not decode: {e}");
                false
            }
        },
        Err(e) => {
            log::warn!("[events] the bootstrap failed: {e:#}");
            false
        }
    };
    if landed {
        requery_operations(app, door);
    }
}

/// Ask the daemon about every operation this client still awaits, and settle
/// the ones that finished while the stream was down (#0121).
///
/// The re-query rule: a re-bootstrap empties the connection's queue, so an
/// `operation.finished` published in the gap is never replayed. The holds come
/// back through the snapshot; an operation comes back through
/// `operation.status`. A terminal answer lands exactly as the event would have;
/// a live one stays awaited, since its finish now arrives above the watermark.
/// A refusal means the daemon no longer knows the id (it forgot it past its
/// 256-operation window), so the await is dropped with its spinner share: no
/// answer will ever come. Any other failure is treated the same way, because
/// an await nobody can settle is a spinner that never stops.
///
/// Nothing is asked when nothing is awaited, which is what keeps a plain
/// reconnect to exactly one `state.bootstrap`. A daemon that restarted has
/// already emptied the table in [`EventState::watermark`]: its ids were never
/// this instance's to answer.
fn requery_operations(app: &mut App, door: &dyn Queries) {
    let mut ids: Vec<String> = app.events.started.keys().cloned().collect();
    ids.sort();
    for id in ids {
        match door.call("operation.status", json!({ "operation_id": id })) {
            Ok(status) => app.settle_from_status(&id, &status),
            Err(e) => {
                log::warn!("[events] operation {id} cannot be settled, dropping the wait: {e:#}");
                if app.events.started.remove(&id).is_some() {
                    app.bg_count = app.bg_count.saturating_sub(1);
                }
            }
        }
    }
}
