//! The wire vocabulary of a state change, and one connection's outbound queue
//! (P3a-U6).
//!
//! [`Change`] is what the daemon commits; [`Event`] is what a client receives,
//! and [`Event::from_change`] is the one bridge between them. The difference is
//! not cosmetic: counts travel as an [`Event::Invalidate`] of the query whose
//! cached answer went stale, which is what lets a hundred of them coalesce into
//! one thing to re-read, while a small whole resource travels as an
//! [`Event::Replace`] a client can apply without asking anything back.
//!
//! [`Outbound`] is the only buffer between the fan-out and a socket. It is
//! bounded twice, by [`Subscriber::max_events`] and by [`Subscriber::max_bytes`],
//! and a connection that stops reading fills it and then loses its domain
//! events rather than the daemon's memory: the overflow discards what is
//! queued, poisons the queue and asks the client for a fresh
//! `state.bootstrap`. The unbounded [`EventQueue`](super::EventQueue) behind it
//! is drained eagerly by the connection task, so it is a hand-off and never a
//! backlog.
//!
//! # The push algorithm
//!
//! 1. **Poisoned and domain.** A domain event pushed onto a poisoned queue is
//!    dropped: everything the client holds is already wrong, and only
//!    [`Outbound::rebootstrap`] ends that.
//! 2. **Coalesce.** An event whose coalescing key matches a queued one replaces
//!    it, takes the new revision and moves to the tail, so `pop` order stays
//!    revision order. `Replace` is keyed by `(kind, resource)`, `Invalidate` by
//!    `(resource, scope)`, and `Remove` and `Lifecycle` have no key: a removal
//!    is a fact about a moment, and merging two would move the earlier one past
//!    whatever happened between them. For the same reason a merge never
//!    crosses a lifecycle event queued after the entry it would replace: the
//!    event is appended instead, so a change committed before `config.changed`
//!    is read before it (PERSO-337).
//! 3. **Fit.** An event that keeps both caps is appended.
//! 4. **Overflow.** Otherwise every queued domain event is discarded, the
//!    queued lifecycle events are kept in their order, the queue is poisoned
//!    and one `state.resync_required` marker is appended behind them. A
//!    lifecycle event that fits after the discard is still queued, because it
//!    is in no snapshot and a re-bootstrap would not bring it back.

use std::collections::VecDeque;

use mp_protocol::events::{
    is_domain_kind, KIND_ACCOUNT_STATE_CHANGED, KIND_CONVERSATION_PATCH, KIND_DRAFT_CHANGED,
    KIND_DRAFT_INVALID, KIND_LIST_PATCH, KIND_MUTATIONS_ROLLED_BACK, KIND_SYNC_COMPLETED,
};
/// The kinds an [`Event::Invalidate`] and an [`Event::Remove`] travel as, which
/// the protocol crate owns beside the rest of [`mp_protocol::events::DOMAIN_KINDS`].
pub use mp_protocol::events::{KIND_INVALIDATE, KIND_REMOVE};
use serde_json::{json, Value};

use crate::daemon::dispatch::ResourceId;

use super::{Change, Revision};

/// The `reason` a queue overflow asks a client to resync with, and the string
/// `crates/mp-protocol/fixtures/notification.resync_required.json` carries.
pub const REASON_QUEUE_OVERFLOW: &str = "event_queue_overflow";

/// Test-only hook: commit this many `MailboxCounts` changes against the first
/// configured account after **every** `state.bootstrap`, with mailbox slugs
/// `burst-<i>` from a counter that never restarts for the life of the process.
///
/// Phase 3a commits no change of its own, so nothing would ever fill a queue
/// and the backpressure paths would be untestable. Distinct slugs are the
/// point: they are distinct resources, so no two of them coalesce and the queue
/// really fills. On the
/// [`FAKE_READY_ENV`](super::FAKE_READY_ENV) precedent: no flag exposes it and
/// `mp --help` never moves. Documented in `docs/daemon-operations.md`.
pub const FAKE_EVENT_BURST_ENV: &str = "MAILYPOPPINS_DAEMON_FAKE_EVENT_BURST";

/// How many changes [`FAKE_EVENT_BURST_ENV`] asks for, or `None` when it is
/// unset, is not a number, or is zero.
pub fn fake_event_burst() -> Option<u64> {
    let count = std::env::var(FAKE_EVENT_BURST_ENV)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    (count > 0).then_some(count)
}

// ---------------------------------------------------------------------------
// The wire vocabulary
// ---------------------------------------------------------------------------

/// One thing a client is told, in the form it travels.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A small whole resource, superseded by its newest payload.
    Replace {
        /// The event kind, which selects the client's handler.
        kind: &'static str,
        /// The whole of what the kind carries.
        payload: Value,
    },
    /// A cached query over a resource went stale and must be re-read.
    Invalidate {
        /// What to re-read.
        resource: ResourceId,
        /// Which query over it, as the identity of a cached answer.
        scope: Value,
    },
    /// A resource is gone.
    Remove {
        /// What no longer exists.
        resource: ResourceId,
    },
    /// Something about the daemon rather than about state: no snapshot carries
    /// it, so no overflow discards it and no re-bootstrap recovers it.
    Lifecycle {
        /// The event kind.
        kind: &'static str,
        /// The whole of what the kind carries.
        payload: Value,
    },
    /// The rows one user action changed in one mailbox, a
    /// [`mp_protocol::listing::ListPatch`] (D3b). A domain event, so an
    /// overflow discards it and the re-bootstrap it asks for re-reads the
    /// windows, and keyless like a removal: two patches are two edits a
    /// client applies in order.
    Patch {
        /// The serialised [`mp_protocol::listing::ListPatch`].
        payload: Value,
    },
    /// The conversations one change altered in one mailbox, a
    /// [`mp_protocol::listing::ConversationPatch`] (D3h), published after the
    /// same change's [`Event::Patch`]es. A domain event and keyless, as they
    /// are.
    ConversationPatch {
        /// The serialised [`mp_protocol::listing::ConversationPatch`].
        payload: Value,
    },
}

impl Event {
    /// The one bridge from the daemon's vocabulary to the wire's.
    ///
    /// Counts invalidate rather than replace because that is what makes them
    /// coalescible; readiness and a draft are replaced whole because they are
    /// small and a client that re-queried them would learn nothing the payload
    /// did not already carry.
    pub fn from_change(change: &Change) -> Event {
        match change {
            Change::AccountReady { .. } | Change::AccountBlocked { .. } => Event::Replace {
                kind: KIND_ACCOUNT_STATE_CHANGED,
                payload: change.payload(),
            },
            Change::DraftUpsert { .. } => Event::Replace {
                kind: KIND_DRAFT_CHANGED,
                payload: change.payload(),
            },
            // The same resource a parsed draft replaces, so a client that
            // fixes a broken file sees a replacement rather than a second row.
            Change::DraftInvalid { .. } => Event::Replace {
                kind: KIND_DRAFT_INVALID,
                payload: change.payload(),
            },
            Change::MailboxCounts {
                account, mailbox, ..
            } => Event::Invalidate {
                resource: ResourceId::new(format!("mailbox:{account}/{mailbox}")),
                scope: json!({"query": "counts"}),
            },
            Change::OutboxCounts { account, .. } => Event::Invalidate {
                resource: ResourceId::new(format!("outbox:{account}")),
                scope: json!({"query": "counts"}),
            },
            Change::DraftRemoved { account, id } => Event::Remove {
                resource: ResourceId::new(format!("draft:{account}/{id}")),
            },
            // Lifecycle, so it merges with nothing and survives an overflow
            // discard. Two ticks are two facts about two moments: merging a
            // warning into a later clean tick would present that tick as
            // clean, which is what the detectors behind the severity exist to
            // prevent. A `Replace` could not express it, because every
            // `Replace` is keyed by `(kind, resource)` and coalesces by
            // construction.
            Change::SyncCompleted(_) => Event::Lifecycle {
                kind: KIND_SYNC_COMPLETED,
                payload: change.payload(),
            },
            // Lifecycle for the same reason: two rollbacks are two facts, and
            // merging them would under-report the first one's count.
            Change::MutationsRolledBack(_) => Event::Lifecycle {
                kind: KIND_MUTATIONS_ROLLED_BACK,
                payload: change.payload(),
            },
        }
    }

    /// The resource this event addresses, which is half of a [`Event::Replace`]'s
    /// coalescing key and all of an [`Event::Invalidate`]'s.
    ///
    /// A `Replace` of a kind that names no resource replaces the whole of that
    /// kind, so it has no resource and coalesces with every other `Replace` of
    /// the same kind.
    pub fn resource(&self) -> Option<ResourceId> {
        match self {
            Event::Replace { kind, payload } => match *kind {
                KIND_ACCOUNT_STATE_CHANGED => Some(ResourceId::new(format!(
                    "account:{}",
                    payload.get("account")?.as_str()?
                ))),
                KIND_DRAFT_CHANGED | KIND_DRAFT_INVALID => Some(ResourceId::new(format!(
                    "draft:{}/{}",
                    payload.get("account")?.as_str()?,
                    payload.get("id")?.as_str()?
                ))),
                _ => None,
            },
            Event::Invalidate { resource, .. } | Event::Remove { resource } => {
                Some(resource.clone())
            }
            Event::Lifecycle { .. } | Event::Patch { .. } | Event::ConversationPatch { .. } => {
                None
            }
        }
    }

    /// The `kind` of the `state.event` this travels as.
    pub fn kind(&self) -> &'static str {
        match self {
            Event::Replace { kind, .. } | Event::Lifecycle { kind, .. } => kind,
            Event::Invalidate { .. } => KIND_INVALIDATE,
            Event::Remove { .. } => KIND_REMOVE,
            Event::Patch { .. } => KIND_LIST_PATCH,
            Event::ConversationPatch { .. } => KIND_CONVERSATION_PATCH,
        }
    }

    /// The `payload` of the `state.event` this travels as, always an object so
    /// a kind can gain fields.
    pub fn payload(&self) -> Value {
        match self {
            Event::Replace { payload, .. }
            | Event::Lifecycle { payload, .. }
            | Event::Patch { payload }
            | Event::ConversationPatch { payload } => payload.clone(),
            Event::Invalidate { resource, scope } => {
                json!({"resource": resource.as_str(), "scope": scope})
            }
            Event::Remove { resource } => json!({"resource": resource.as_str()}),
        }
    }

    /// Whether this is a lifecycle event, the one predicate the overflow path
    /// branches on.
    pub fn is_lifecycle(&self) -> bool {
        matches!(self, Event::Lifecycle { .. })
    }

    /// Whether the protocol's [`DOMAIN_KINDS`](mp_protocol::events::DOMAIN_KINDS)
    /// classify this event's kind the way [`Event::is_lifecycle`] does.
    ///
    /// A client and a test tell a domain event from a lifecycle one by its
    /// kind alone, so a kind the list classified the other way would be one
    /// the poison drops while a client expects it to survive, or the reverse.
    pub fn kind_is_classified(&self) -> bool {
        is_domain_kind(self.kind()) != self.is_lifecycle()
    }

    /// What this event weighs in a queue: the bytes it would put on the wire,
    /// which is what the byte cap bounds.
    fn weight(&self) -> usize {
        self.payload().to_string().len() + self.kind().len()
    }

    /// Whether [`Event::key`] would be `key`, without building it.
    fn has_key(&self, key: &Key) -> bool {
        match (self, key) {
            (
                Event::Replace { kind, .. },
                Key::Replace {
                    kind: wanted,
                    resource,
                },
            ) => kind == wanted && self.resource() == *resource,
            (
                Event::Invalidate { resource, scope },
                Key::Invalidate {
                    resource: wanted,
                    scope: wanted_scope,
                },
            ) => resource == wanted && scope == wanted_scope,
            _ => false,
        }
    }

    /// The key two events coalesce on, or `None` for an event that merges with
    /// nothing.
    fn key(&self) -> Option<Key> {
        match self {
            Event::Replace { kind, .. } => Some(Key::Replace {
                kind,
                resource: self.resource(),
            }),
            Event::Invalidate { resource, scope } => Some(Key::Invalidate {
                resource: resource.clone(),
                scope: scope.clone(),
            }),
            Event::Remove { .. }
            | Event::Lifecycle { .. }
            | Event::Patch { .. }
            | Event::ConversationPatch { .. } => None,
        }
    }
}

/// What makes two queued events one.
#[derive(Clone, Debug, PartialEq)]
enum Key {
    /// One kind's answer for one resource, or the whole of a kind that names
    /// no resource.
    Replace {
        kind: &'static str,
        resource: Option<ResourceId>,
    },
    /// One cached query over one resource.
    Invalidate { resource: ResourceId, scope: Value },
}

// ---------------------------------------------------------------------------
// The queue
// ---------------------------------------------------------------------------

/// The bounds one connection's outbound queue is held to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subscriber {
    /// How many entries may be queued before the queue overflows.
    pub max_events: usize,
    /// How many bytes of queued payload may be held before it overflows.
    pub max_bytes: usize,
}

impl Default for Subscriber {
    /// The two numbers the plan fixes: 512 events and 4 MiB.
    fn default() -> Self {
        Subscriber {
            max_events: 512,
            max_bytes: 4 * 1024 * 1024,
        }
    }
}

/// What one [`Outbound::push`] did with its event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Push {
    /// Appended as a new entry.
    Queued,
    /// Merged into a queued entry, which took its payload and its revision.
    Coalesced,
    /// Not queued: either the queue is poisoned, or this push overflowed it.
    Overflowed,
}

/// One thing the socket writer sends.
#[derive(Clone, Debug, PartialEq)]
pub enum Outgoing {
    /// A `state.event` notification, at the revision it committed at.
    Event(Revision, Event),
    /// The `state.resync_required` control notification.
    ResyncRequired {
        /// Why the client must bootstrap again.
        reason: String,
    },
}

/// One queued item, either an event or the control message behind it.
#[derive(Debug)]
enum Entry {
    Event {
        revision: Revision,
        event: Event,
        bytes: usize,
    },
    Resync,
}

/// One connection's outbound queue: the only buffer between the fan-out and its
/// socket, and therefore the only thing a stalled client can grow.
#[derive(Debug)]
pub struct Outbound {
    limits: Subscriber,
    queue: VecDeque<Entry>,
    /// The queued events' weight; the control message is not a payload a client
    /// made the daemon hold, so it does not count.
    bytes: usize,
    /// How many entries are events, so the event cap is a cap on payloads
    /// rather than on the marker that empties the queue.
    events: usize,
    poisoned: bool,
    /// The last revision offered, for the debug assertion in
    /// [`Outbound::push`] that the caller's order really is non-decreasing.
    /// Not cleared by [`Outbound::rebootstrap`]: the counter it comes from
    /// never goes backwards either.
    last_offered: Option<Revision>,
}

impl Outbound {
    /// An empty queue held to `limits`.
    pub fn new(limits: Subscriber) -> Self {
        Outbound {
            limits,
            queue: VecDeque::new(),
            bytes: 0,
            events: 0,
            poisoned: false,
            last_offered: None,
        }
    }

    /// Offer one event, in non-decreasing revision order.
    ///
    /// The caller pushes in that order by construction, because a revision is
    /// taken under the same lock that fans the change out and
    /// [`EventQueue::drain_all`](super::EventQueue::drain_all) merges the two
    /// queues under both locks at once. A release build does not police it -
    /// there is nothing useful to do about it on a live socket - but a debug
    /// build fails loudly, because an out-of-order offer is a lost event: the
    /// client watermarks at the highest revision it has seen and drops the
    /// straggler as a duplicate.
    pub fn push(&mut self, revision: Revision, event: Event) -> Push {
        debug_assert!(
            self.last_offered.is_none_or(|last| revision >= last),
            "revisions must arrive non-decreasing: {revision:?} after {:?}",
            self.last_offered
        );
        self.last_offered = Some(revision);
        let lifecycle = event.is_lifecycle();
        if self.poisoned && !lifecycle {
            return Push::Overflowed;
        }

        let weight = event.weight();
        if let Some(key) = event.key() {
            if let Some(at) = self.position_of(&key) {
                let queued = match &self.queue[at] {
                    Entry::Event { bytes, .. } => *bytes,
                    Entry::Resync => 0,
                };
                let merged = self.bytes - queued + weight;
                if merged <= self.limits.max_bytes {
                    self.queue.remove(at);
                    self.queue.push_back(Entry::Event {
                        revision,
                        event,
                        bytes: weight,
                    });
                    self.bytes = merged;
                    return Push::Coalesced;
                }
                // A merge that no longer fits is an overflow like any other:
                // falling through keeps one discard path instead of two.
                return self.overflow(revision, event, weight, lifecycle);
            }
        }

        if self.fits(weight) {
            self.append(revision, event, weight);
            return Push::Queued;
        }
        self.overflow(revision, event, weight, lifecycle)
    }

    /// The oldest thing the socket writer should send, or `None`.
    pub fn pop(&mut self) -> Option<Outgoing> {
        match self.queue.pop_front()? {
            Entry::Event {
                revision,
                event,
                bytes,
            } => {
                self.bytes -= bytes;
                self.events -= 1;
                Some(Outgoing::Event(revision, event))
            }
            Entry::Resync => Some(Outgoing::ResyncRequired {
                reason: REASON_QUEUE_OVERFLOW.to_string(),
            }),
        }
    }

    /// How many items [`Outbound::pop`] will return, the control message
    /// included.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether there is nothing to send.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// How many queued items are events, the control message left out.
    pub fn events(&self) -> usize {
        self.events
    }

    /// What the queued events weigh, which never exceeds
    /// [`Subscriber::max_bytes`].
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether the queue has overflowed and is refusing domain events until the
    /// client bootstraps again.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Start again behind a fresh snapshot: the poison clears and everything
    /// queued goes, because the snapshot the client is about to apply
    /// supersedes all of it.
    pub fn rebootstrap(&mut self) {
        self.queue.clear();
        self.bytes = 0;
        self.events = 0;
        self.poisoned = false;
    }

    /// Where a queued entry shares `key` with no lifecycle event behind it,
    /// if one does.
    ///
    /// A merge moves the queued change to the tail with the newer revision,
    /// so it may not cross a lifecycle event queued after it: the client
    /// would read the lifecycle event first, `config.changed` before the
    /// account state of the swap it closes (PERSO-337). The search runs from
    /// the tail and stops at the first lifecycle event, so a change queued
    /// after one still merges with the next.
    ///
    /// Compared in place rather than through [`Event::key`]: that clones a
    /// resource and a scope per queued entry, and a push scans the whole queue,
    /// so filling a 512-entry queue cost a quarter of a million allocations.
    fn position_of(&self, key: &Key) -> Option<usize> {
        for (at, entry) in self.queue.iter().enumerate().rev() {
            match entry {
                Entry::Event { event, .. } if event.is_lifecycle() => return None,
                Entry::Event { event, .. } if event.has_key(key) => return Some(at),
                _ => {}
            }
        }
        None
    }

    /// Whether one more event of `weight` keeps both caps.
    fn fits(&self, weight: usize) -> bool {
        self.events < self.limits.max_events && self.bytes + weight <= self.limits.max_bytes
    }

    fn append(&mut self, revision: Revision, event: Event, weight: usize) {
        self.queue.push_back(Entry::Event {
            revision,
            event,
            bytes: weight,
        });
        self.bytes += weight;
        self.events += 1;
    }

    /// Discard the queued domain events, keep the lifecycle ones, poison the
    /// queue once, and take the offered event if it is a lifecycle event that
    /// now fits.
    fn overflow(
        &mut self,
        revision: Revision,
        event: Event,
        weight: usize,
        lifecycle: bool,
    ) -> Push {
        self.queue.retain(|entry| match entry {
            Entry::Event { event, .. } => event.is_lifecycle(),
            Entry::Resync => true,
        });
        self.bytes = self
            .queue
            .iter()
            .map(|entry| match entry {
                Entry::Event { bytes, .. } => *bytes,
                Entry::Resync => 0,
            })
            .sum();
        self.events = self
            .queue
            .iter()
            .filter(|entry| matches!(entry, Entry::Event { .. }))
            .count();
        if !self.poisoned {
            self.poisoned = true;
            self.queue.push_back(Entry::Resync);
        }
        if lifecycle && self.fits(weight) {
            self.append(revision, event, weight);
            return Push::Queued;
        }
        Push::Overflowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The env hook is absent unless it is a number above zero, exactly as the
    /// readiness hook behaves.
    #[test]
    fn the_burst_is_absent_unless_it_is_a_positive_number() {
        assert_eq!(FAKE_EVENT_BURST_ENV, "MAILYPOPPINS_DAEMON_FAKE_EVENT_BURST");
        assert!(fake_event_burst().is_none());
    }

    /// The two wire kinds this unit adds, which `docs/daemon-protocol.md` and
    /// the two `notification.state_*` fixtures spell the same way.
    #[test]
    fn the_two_new_kinds_are_the_documented_strings() {
        assert_eq!(KIND_INVALIDATE, "state.invalidate");
        assert_eq!(KIND_REMOVE, "state.remove");
        assert_eq!(REASON_QUEUE_OVERFLOW, "event_queue_overflow");
    }

    /// A payload big enough to matter weighs at least what it carries, which is
    /// what makes the byte cap a bound on memory.
    #[test]
    fn an_events_weight_covers_its_payload() {
        let event = Event::Invalidate {
            resource: ResourceId::new("mailbox:alpha/inbox"),
            scope: json!({"blob": "x".repeat(4096)}),
        };
        assert!(event.weight() >= 4096);
    }

    /// Only the two coalescible variants have a key, and a `Remove` has none in
    /// either direction.
    #[test]
    fn only_replace_and_invalidate_carry_a_coalescing_key() {
        assert!(Event::from_change(&Change::AccountReady {
            account: "alpha".to_string()
        })
        .key()
        .is_some());
        assert!(Event::from_change(&Change::MailboxCounts {
            account: "alpha".to_string(),
            mailbox: "inbox".to_string(),
            total: 0,
            unread: 0,
            badge: 0,
        })
        .key()
        .is_some());
        assert!(Event::from_change(&Change::DraftRemoved {
            account: "alpha".to_string(),
            id: "d1".to_string(),
        })
        .key()
        .is_none());
        assert!(Event::Lifecycle {
            kind: "daemon.shutting_down",
            payload: json!({}),
        }
        .key()
        .is_none());
    }

    /// One change of every variant, which [`variant_index`] proves complete.
    fn one_change_of_each_variant() -> Vec<Change> {
        let account = || "alpha".to_string();
        vec![
            Change::AccountReady { account: account() },
            Change::AccountBlocked {
                account: account(),
                reason: "no store".to_string(),
            },
            Change::MailboxCounts {
                account: account(),
                mailbox: "inbox".to_string(),
                total: 1,
                unread: 0,
                badge: 0,
            },
            Change::DraftUpsert {
                account: account(),
                id: "d1".to_string(),
                path: "/drafts/d1.md".to_string(),
                to: None,
                subject: String::new(),
                status: "draft".to_string(),
                valid: true,
                ready: false,
                server: None,
                version: None,
            },
            Change::DraftInvalid {
                account: account(),
                id: "d2".to_string(),
                path: "/drafts/d2.md".to_string(),
                diagnostics: Vec::new(),
            },
            Change::DraftRemoved {
                account: account(),
                id: "d1".to_string(),
            },
            Change::OutboxCounts {
                account: account(),
                queued: 1,
                failed: 0,
            },
            Change::SyncCompleted(crate::daemon::sync_outcome::from_sync_result(
                "alpha",
                &crate::sync::SyncResult::default(),
                0,
                None,
            )),
            Change::MutationsRolledBack(mp_protocol::events::MutationsRolledBack {
                account: account(),
                failed: 1,
            }),
        ]
    }

    /// The position of `change`'s variant in [`one_change_of_each_variant`].
    ///
    /// No wildcard arm: a new variant stops this from compiling, which is the
    /// prompt to give it the next index and one change in the list.
    fn variant_index(change: &Change) -> usize {
        match change {
            Change::AccountReady { .. } => 0,
            Change::AccountBlocked { .. } => 1,
            Change::MailboxCounts { .. } => 2,
            Change::DraftUpsert { .. } => 3,
            Change::DraftInvalid { .. } => 4,
            Change::DraftRemoved { .. } => 5,
            Change::OutboxCounts { .. } => 6,
            Change::SyncCompleted(_) => 7,
            Change::MutationsRolledBack(_) => 8,
        }
    }

    /// The protocol's `DOMAIN_KINDS` are exactly the kinds a committed change
    /// travels as when it is not a lifecycle event: a client and a test tell
    /// the two apart by kind alone, and the poison drops one and keeps the
    /// other.
    #[test]
    fn the_protocols_domain_kinds_are_the_kinds_a_change_travels_as_outside_lifecycle() {
        let changes = one_change_of_each_variant();
        let indices: Vec<usize> = changes.iter().map(variant_index).collect();
        assert_eq!(
            indices,
            (0..changes.len()).collect::<Vec<_>>(),
            "one change of every variant, in variant order"
        );

        let mut domain: Vec<&str> = Vec::new();
        for change in &changes {
            let event = Event::from_change(change);
            assert!(
                event.kind_is_classified(),
                "{change:?} travels as {}, which DOMAIN_KINDS classifies the other way",
                event.kind()
            );
            if !event.is_lifecycle() && !domain.contains(&event.kind()) {
                domain.push(event.kind());
            }
        }
        // The one domain kind no change travels as: a write path publishes
        // its patch straight through `CanonicalState::publish`, whose debug
        // check holds it to the same classification.
        let patch = Event::Patch {
            payload: json!({"account": "a", "mailbox": "inbox", "total": 0, "ops": []}),
        };
        assert!(patch.kind_is_classified() && !patch.is_lifecycle());
        domain.push(patch.kind());
        let conversations = Event::ConversationPatch {
            payload: json!({"account": "a", "mailbox": "inbox", "ops": []}),
        };
        assert!(conversations.kind_is_classified() && !conversations.is_lifecycle());
        domain.push(conversations.kind());
        domain.sort_unstable();
        let mut listed = mp_protocol::events::DOMAIN_KINDS.to_vec();
        listed.sort_unstable();
        assert_eq!(
            domain, listed,
            "every domain kind is one a change travels as, and no change travels as an \
             unlisted one"
        );
    }
}
