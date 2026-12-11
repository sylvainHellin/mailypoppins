//! The open message's place in its conversation, for the reader title and
//! the status line (PERSO-429): `3 of 5`, oldest first.
//!
//! In a conversation list the position comes from the expanded members the
//! list already holds. In a flat list it comes from one `message.thread`
//! call per opened message, sent beside the body read and cached per
//! conversation: every member of an answered conversation is mapped, so
//! opening another one makes no call. An answer never holds the body back
//! (the session answers in order and the body read goes out first), and a
//! failed or late answer shows no counter.
//!
//! The cache holds at most [`THREAD_POSITIONS_CAP`] conversations and is
//! emptied when it would hold more, when the account or the list generation
//! moves (a reload, a sync tick's reload, an optimistic removal) and on any
//! event that may change a conversation ([`ThreadPositions::clear`]), so a
//! count never outlives the list it was read for.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use mp_protocol::listing::ThreadListing;
use serde_json::json;

use super::App;

/// The conversations the flat-list cache holds before it starts again.
pub const THREAD_POSITIONS_CAP: usize = 64;

/// What a cached position answers to: the account index and the list
/// generation it was read under, and the cache's own epoch, which
/// [`ThreadPositions::clear`] moves so an answer sent before it is dropped.
type Ticket = (usize, u64, u64);

/// One `message.thread` answer, `None` when the call failed or its answer
/// did not decode.
pub struct ThreadAnswer {
    ticket: Ticket,
    row_id: i64,
    listing: Option<ThreadListing>,
}

/// The flat list's cache of conversation positions, by message row id.
pub struct ThreadPositions {
    /// The account and generation the cache is for, `None` before the first
    /// refresh.
    scope: Option<(usize, u64)>,
    epoch: u64,
    /// Every member of an answered conversation, and the row asked for,
    /// mapped to its 1-based place and the conversation's size.
    rows: HashMap<i64, (usize, usize)>,
    /// How many conversations `rows` holds.
    threads: usize,
    /// The row a `message.thread` call is out for.
    in_flight: Option<i64>,
    /// The rows whose call failed under this scope, not asked again.
    failed: HashSet<i64>,
    answers: (mpsc::Sender<ThreadAnswer>, mpsc::Receiver<ThreadAnswer>),
}

impl Default for ThreadPositions {
    fn default() -> Self {
        Self {
            scope: None,
            epoch: 0,
            rows: HashMap::new(),
            threads: 0,
            in_flight: None,
            failed: HashSet::new(),
            answers: mpsc::channel(),
        }
    }
}

impl ThreadPositions {
    /// Forget every position and failure: a call still out is dropped when
    /// it lands.
    pub fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.rows.clear();
        self.threads = 0;
        self.failed.clear();
    }

    /// Start again when the account or the list generation moved.
    fn rescope(&mut self, scope: (usize, u64)) {
        if self.scope != Some(scope) {
            self.clear();
            self.scope = Some(scope);
        }
    }

    fn ticket(&self) -> Option<Ticket> {
        self.scope
            .map(|(account, generation)| (account, generation, self.epoch))
    }

    /// The cached place of `row_id` under `scope`, `None` for a message
    /// alone in its conversation.
    fn position(&self, scope: (usize, u64), row_id: i64) -> Option<(usize, usize)> {
        if self.scope != Some(scope) {
            return None;
        }
        self.rows
            .get(&row_id)
            .copied()
            .filter(|&(_, total)| total >= 2)
    }

    /// Whether `row_id` still needs a call: not cached, not failed, and no
    /// call out (one at a time, as the session answers in order).
    fn wants(&self, row_id: i64) -> bool {
        self.in_flight.is_none()
            && !self.rows.contains_key(&row_id)
            && !self.failed.contains(&row_id)
    }

    /// Map the conversation `listing` answers for `row_id`: its received
    /// members oldest first, as `ThreadListing` lists them, drafts left out.
    fn land(&mut self, row_id: i64, listing: &ThreadListing) {
        let members: Vec<_> = listing
            .messages
            .iter()
            .filter(|m| m.draft_id.is_none() && m.id != 0)
            .collect();
        let total = members.len();
        let current = members
            .iter()
            .position(|m| m.current)
            .or_else(|| members.iter().position(|m| m.id == row_id));
        if self.threads >= THREAD_POSITIONS_CAP {
            self.rows.clear();
            self.threads = 0;
        }
        self.threads += 1;
        for (i, m) in members.iter().enumerate() {
            self.rows.insert(m.id, (i + 1, total));
        }
        // The row asked for may be a second copy of the current member,
        // which the listing dedups away by `Message-ID`.
        let own = current.map_or((1, total.max(1)), |i| (i + 1, total));
        self.rows.insert(row_id, own);
    }
}

impl App {
    /// The open message's place in its conversation and the conversation's
    /// size, oldest first: `Some((3, 5))` for the third of five. `None` for a
    /// message alone in its conversation, a draft, a collapsed conversation,
    /// and in a flat list until its `message.thread` answer has landed.
    pub fn conversation_position(&self) -> Option<(usize, usize)> {
        if let Some((_, members, open)) = self.open_conversation() {
            // Drafts are left out, as `ThreadListing` leaves them out of a
            // flat list's count.
            members.get(open)?.msg?;
            let at = members[..open].iter().filter(|e| e.msg.is_some()).count() + 1;
            let total = members.iter().filter(|e| e.msg.is_some()).count();
            return (total >= 2).then_some((at, total));
        }
        let row = self.flat_list_row()?;
        self.thread_positions
            .position((self.active_account, self.mailbox_load_generation), row)
    }

    /// The row id of the cursor's received message in a flat list, which is
    /// what a `message.thread` call is asked for.
    fn flat_list_row(&self) -> Option<i64> {
        if self.conversation_mode() {
            return None;
        }
        let entry = self.selected_email()?;
        if entry.conv.is_some() || entry.draft_id.is_some() || entry.skip.is_some() {
            return None;
        }
        Some(entry.msg?.row_id())
    }

    /// Ask for the cursor's conversation when a flat list does not know it
    /// yet. Called from [`crate::ui::prepare`] after the body read, so the
    /// body goes out first; returns without waiting.
    pub fn refresh_thread_position(&mut self) {
        self.thread_positions
            .rescope((self.active_account, self.mailbox_load_generation));
        let Some(row_id) = self.flat_list_row() else {
            return;
        };
        if !self.thread_positions.wants(row_id) {
            return;
        }
        let (Some(session), Some(ticket)) = (self.session.as_ref(), self.thread_positions.ticket())
        else {
            return;
        };
        let account = self.account_config.name.clone();
        let answers = self.thread_positions.answers.0.clone();
        let params = json!({"account": account, "row_id": row_id});
        session.dispatch("message.thread", params, move |answer| {
            // A failure is logged and shows no counter: the position is an
            // aside, never worth a line on the status bar.
            let listing = answer
                .and_then(|value| {
                    serde_json::from_value::<ThreadListing>(value).map_err(|e| e.to_string())
                })
                .map_err(|e| {
                    log::warn!("[queries] row {row_id} of {account}: no conversation: {e}")
                })
                .ok();
            let _ = answers.send(ThreadAnswer {
                ticket,
                row_id,
                listing,
            });
        });
        self.thread_positions.in_flight = Some(row_id);
    }

    /// Land the `message.thread` answers that have come back; one sent
    /// under another account, generation or epoch is dropped. `true` when
    /// any came back.
    pub(super) fn take_thread_answers(&mut self) -> bool {
        let mut any = false;
        while let Ok(answer) = self.thread_positions.answers.1.try_recv() {
            any = true;
            let positions = &mut self.thread_positions;
            positions.in_flight = None;
            if positions.ticket() != Some(answer.ticket) {
                continue;
            }
            match answer.listing {
                Some(listing) => positions.land(answer.row_id, &listing),
                None => {
                    positions.failed.insert(answer.row_id);
                }
            }
        }
        any
    }

    /// Whether a `message.thread` call is out.
    pub(super) fn thread_position_pending(&self) -> bool {
        self.thread_positions.in_flight.is_some()
    }

    /// Put `row_id` in the conversation `members` (row ids, oldest first) as
    /// if `message.thread` had answered, for a fixture with no daemon.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prime_thread_position(&mut self, row_id: i64, members: &[i64]) {
        use mp_protocol::listing::ThreadMessage;
        let scope = (self.active_account, self.mailbox_load_generation);
        self.thread_positions.rescope(scope);
        let listing = ThreadListing {
            messages: members
                .iter()
                .map(|&id| ThreadMessage {
                    id,
                    current: id == row_id,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        self.thread_positions.land(row_id, &listing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_protocol::listing::ThreadMessage;

    fn listing(ids: &[i64], current: i64) -> ThreadListing {
        ThreadListing {
            messages: ids
                .iter()
                .map(|&id| ThreadMessage {
                    id,
                    current: id == current,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Every member of an answered conversation is mapped, oldest first as
    /// the listing orders it, whatever its row id.
    #[test]
    fn an_answer_maps_every_member_oldest_first() {
        let mut cache = ThreadPositions::default();
        cache.rescope((0, 1));
        cache.land(9, &listing(&[40, 12, 9, 50, 3], 9));
        assert_eq!(cache.position((0, 1), 9), Some((3, 5)));
        assert_eq!(cache.position((0, 1), 40), Some((1, 5)));
        assert_eq!(cache.position((0, 1), 3), Some((5, 5)));
        assert!(!cache.wants(12));
        assert_eq!(cache.position((0, 2), 9), None, "another generation");
    }

    /// A flat list's place counts the letters only: the two drafts the
    /// listing interleaves, row id 0 as the daemon sends them, take no place.
    #[test]
    fn a_flat_list_place_leaves_the_drafts_out() {
        let draft = |id: &str| ThreadMessage {
            id: 0,
            draft_id: Some(id.to_string()),
            ..Default::default()
        };
        let mut answer = listing(&[12, 9, 30], 9);
        answer.messages.insert(1, draft("d1"));
        answer.messages.push(draft("d2"));
        let mut cache = ThreadPositions::default();
        cache.rescope((0, 1));
        cache.land(9, &answer);
        assert_eq!(cache.position((0, 1), 9), Some((2, 3)));
        assert_eq!(cache.position((0, 1), 30), Some((3, 3)));
    }

    /// A message alone in its conversation is cached, so it is not asked
    /// for again, and reads no position.
    #[test]
    fn a_lone_message_has_no_position() {
        let mut cache = ThreadPositions::default();
        cache.rescope((0, 1));
        cache.land(7, &listing(&[7], 7));
        assert_eq!(cache.position((0, 1), 7), None);
        assert!(!cache.wants(7));
    }

    /// The cache holds at most its cap of conversations and starts again
    /// past it; a change of scope empties it.
    #[test]
    fn the_cache_is_bounded_and_rescoped() {
        let mut cache = ThreadPositions::default();
        cache.rescope((0, 1));
        // Row ids from 10: a draft member carries id 0.
        for i in 1..=THREAD_POSITIONS_CAP as i64 {
            cache.land(i * 10, &listing(&[i * 10, i * 10 + 1], i * 10));
        }
        assert_eq!(cache.position((0, 1), 10), Some((1, 2)));
        cache.land(5_000, &listing(&[5_000, 5_001], 5_000));
        assert_eq!(cache.position((0, 1), 10), None, "the cache started again");
        assert_eq!(cache.position((0, 1), 5_001), Some((2, 2)));
        cache.rescope((0, 2));
        assert_eq!(cache.position((0, 2), 5_001), None);
    }
}
