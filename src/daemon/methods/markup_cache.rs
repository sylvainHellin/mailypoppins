//! The markup of the messages a reader opened last, so that asking for the
//! same message's HTML again reads no blob and parses nothing (D4).
//!
//! A reader asks for one message's rendition more than once: the desktop
//! reader reloads its frame when the remote-image policy changes or when it
//! comes back to a message, and the TUI's `b` binding materialises it again.
//! Each time, an IMAP row's markup came out of a parse of its raw message,
//! which is a read of up to a 10 MiB blob, a hash check of it and a MIME
//! parse, to answer the markup the last call answered.
//!
//! What is kept is the markup [`read::html_of`] answers, before the inline
//! images are embedded and before the CSP tag: the CSP follows the live
//! `[reader] remote_images` (PERSO-352), so it is applied on every call.
//!
//! An entry is keyed by the account, the row, and the hashes of the row's
//! `html` and `raw` blobs, which the caller reads from the store on every
//! call. The markup is a function of those blobs' bytes, and a blob's hash is
//! the hash of its bytes, so an entry cannot answer for other bytes than the
//! ones it was made from: a row deleted and its id given to another message,
//! another account's row under the same id, or a store replaced by an account
//! reload all name other hashes and miss. A body fetch (PERSO-205) writes the
//! `body` blob, which the markup does not come from. A configuration reload
//! that removes an account drops its entries ([`forget_account`]).
//!
//! The cache is bounded in bytes ([`BUDGET`]) and in entries ([`MOST`]); a
//! markup larger than [`LARGEST`] is never kept, so one large message cannot
//! empty it of every other, and the least recently used entries leave first.
//! A lookup is one hash-map probe and the recency order a linked list of
//! slots, so a call costs the same with one entry kept as with [`MOST`].

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use crate::store::{read, BlobStore, Store};

/// The bytes the cache holds at most, markup and keys.
pub(super) const BUDGET: usize = 16 << 20;

/// The largest markup kept: half the budget, which is also the inline limit of
/// `message.html` (`mp_protocol::rendition::MAX_INLINE_HTML_BYTES`).
pub(super) const LARGEST: usize = BUDGET / 2;

/// The entries the cache holds at most, whatever their bytes.
pub(super) const MOST: usize = 4096;

/// What an entry answers for: one row of one account, as the blobs it read.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    account: String,
    row: i64,
    html: Option<String>,
    raw: Option<String>,
}

impl Key {
    /// The key's strings, its struct, and what an entry holds beside them:
    /// its slot and its place in the index.
    fn cost(&self) -> usize {
        self.account.len()
            + self.html.as_deref().map_or(0, str::len)
            + self.raw.as_deref().map_or(0, str::len)
            + std::mem::size_of::<Key>()
            + std::mem::size_of::<Option<Slot>>()
            + std::mem::size_of::<(Arc<Key>, usize)>()
    }
}

/// The end of the recency list.
const NONE: usize = usize::MAX;

/// One entry, between the one used just before it and the one used just
/// after.
struct Slot {
    key: Arc<Key>,
    markup: Option<String>,
    older: usize,
    newer: usize,
}

/// The entries, as slots linked from the least to the most recently used,
/// the index of their keys, and the bytes they hold.
pub(super) struct Cache {
    budget: usize,
    largest: usize,
    most: usize,
    index: HashMap<Arc<Key>, usize>,
    slots: Vec<Option<Slot>>,
    free: Vec<usize>,
    oldest: usize,
    newest: usize,
    bytes: usize,
}

impl Cache {
    pub(super) fn new(budget: usize, largest: usize, most: usize) -> Cache {
        Cache {
            budget,
            largest,
            most,
            index: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            oldest: NONE,
            newest: NONE,
            bytes: 0,
        }
    }

    fn cost(key: &Key, markup: &Option<String>) -> usize {
        key.cost() + markup.as_deref().map_or(0, str::len)
    }

    fn slot(&mut self, at: usize) -> &mut Slot {
        self.slots[at].as_mut().expect("a linked slot is filled")
    }

    /// Take the slot at `at` out of the recency list.
    fn unlink(&mut self, at: usize) {
        let (older, newer) = {
            let slot = self.slot(at);
            (slot.older, slot.newer)
        };
        match older {
            NONE => self.oldest = newer,
            older => self.slot(older).newer = newer,
        }
        match newer {
            NONE => self.newest = older,
            newer => self.slot(newer).older = older,
        }
    }

    /// Put the slot at `at` at the most recent end of the list.
    fn link_newest(&mut self, at: usize) {
        let newest = self.newest;
        {
            let slot = self.slot(at);
            slot.older = newest;
            slot.newer = NONE;
        }
        match newest {
            NONE => self.oldest = at,
            newest => self.slot(newest).newer = at,
        }
        self.newest = at;
    }

    /// Drop the entry at `at`.
    fn remove(&mut self, at: usize) {
        self.unlink(at);
        let slot = self.slots[at].take().expect("a linked slot is filled");
        self.index.remove(&slot.key);
        self.free.push(at);
        self.bytes -= Self::cost(&slot.key, &slot.markup);
    }

    /// The markup kept for `key`, which becomes the most recently used.
    fn get(&mut self, key: &Key) -> Option<Option<String>> {
        let at = *self.index.get(key)?;
        self.unlink(at);
        self.link_newest(at);
        Some(self.slot(at).markup.clone())
    }

    /// Keep `markup` for `key`, dropping the least recently used entries
    /// until it fits in the bytes and the count; a markup over the largest
    /// kept is not kept.
    fn put(&mut self, key: Key, markup: Option<String>) {
        if let Some(&at) = self.index.get(&key) {
            self.remove(at);
        }
        let cost = Self::cost(&key, &markup);
        if markup.as_deref().map_or(0, str::len) > self.largest
            || cost > self.budget
            || self.most == 0
        {
            return;
        }
        while self.oldest != NONE
            && (self.bytes + cost > self.budget || self.index.len() >= self.most)
        {
            self.remove(self.oldest);
        }
        let key = Arc::new(key);
        let slot = Slot {
            key: Arc::clone(&key),
            markup,
            older: NONE,
            newer: NONE,
        };
        let at = match self.free.pop() {
            Some(at) => {
                self.slots[at] = Some(slot);
                at
            }
            None => {
                self.slots.push(Some(slot));
                self.slots.len() - 1
            }
        };
        self.index.insert(key, at);
        self.link_newest(at);
        self.bytes += cost;
    }

    /// Drop every entry of `account`.
    fn forget_account(&mut self, account: &str) {
        let theirs: Vec<usize> = self
            .index
            .iter()
            .filter(|(key, _)| key.account == account)
            .map(|(_, &at)| at)
            .collect();
        for at in theirs {
            self.remove(at);
        }
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.index.len()
    }
}

static CACHE: LazyLock<Mutex<Cache>> =
    LazyLock::new(|| Mutex::new(Cache::new(BUDGET, LARGEST, MOST)));

/// The markup of `row` of `account` as [`read::html_of`] answers it from the
/// blobs named `html` and `raw`, kept for the next call that names the same.
///
/// `None` when the row has no markup, which is kept as well: a plain-text
/// message asked for its HTML again is refused without a second parse.
/// An answer read while a named blob was missing is not kept, since the file
/// can come back under the same hash and the key would not change.
pub(super) fn markup(
    account: &str,
    blobs: &BlobStore,
    row: i64,
    html: Option<&str>,
    raw: Option<&str>,
) -> Option<String> {
    let key = Key {
        account: account.to_string(),
        row,
        html: html.map(str::to_string),
        raw: raw.map(str::to_string),
    };
    // A panic while the lock was held leaves entries that were each whole
    // when put: the cache stays usable.
    if let Some(kept) = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
    {
        return kept;
    }
    // The read and the parse run outside the lock, so a 10 MiB parse holds
    // up no other reader's hit.
    let (markup, readable) = read::html_of_read(blobs, row, html, raw);
    if readable {
        CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .put(key, markup.clone());
    }
    markup
}

/// The markup of `row` of `account` with the hashes of its `html` and `raw`
/// blobs, read from `store` on this call.
pub(super) fn markup_of_row(
    account: &str,
    store: &Store,
    blobs: &BlobStore,
    row: i64,
) -> (Option<String>, Option<String>, Option<String>) {
    let html = read::blob_hash_of_kind(store, row, "html");
    let raw = read::blob_hash_of_kind(store, row, "raw");
    let markup = markup(account, blobs, row, html.as_deref(), raw.as_deref());
    (markup, html, raw)
}

/// Drop every entry of `account`, which a configuration reload removed.
///
/// An entry of a removed account would never be hit again, since a store made
/// for an account added back under the name names other hashes, but it would
/// hold its bytes until newer entries pushed it out.
pub(crate) fn forget_account(account: &str) {
    CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .forget_account(account);
}

/// Keep `markup` for `row` of `account`, as a read of blobs named `raw`
/// would.
#[cfg(test)]
pub(crate) fn keep(account: &str, row: i64, raw: &str, markup: &str) {
    let key = Key {
        account: account.to_string(),
        row,
        html: None,
        raw: Some(raw.to_string()),
    };
    CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .put(key, Some(markup.to_string()));
}

/// The entries kept for `account`.
#[cfg(test)]
pub(crate) fn entries_of(account: &str) -> usize {
    CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .index
        .keys()
        .filter(|key| key.account == account)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(row: i64, raw: &str) -> Key {
        Key {
            account: "tum".to_string(),
            row,
            html: None,
            raw: Some(raw.to_string()),
        }
    }

    fn markup_of(bytes: usize) -> Option<String> {
        Some("x".repeat(bytes))
    }

    /// The bytes held never pass the budget, the least recently used entry
    /// leaves first, and a hit makes an entry the most recently used.
    #[test]
    fn the_cache_holds_its_budget_and_drops_the_least_recently_used() {
        let entry = Cache::cost(&key(1, "a"), &markup_of(1000));
        let mut cache = Cache::new(3 * entry, 2 * entry, 100);
        cache.put(key(1, "a"), markup_of(1000));
        cache.put(key(2, "b"), markup_of(1000));
        cache.put(key(3, "c"), markup_of(1000));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.bytes(), 3 * entry);

        assert!(cache.get(&key(1, "a")).is_some(), "a hit");
        cache.put(key(4, "d"), markup_of(1000));
        assert!(cache.bytes() <= 3 * entry);
        assert!(
            cache.get(&key(2, "b")).is_none(),
            "the least recently used left"
        );
        assert!(
            cache.get(&key(1, "a")).is_some(),
            "the one used again stayed"
        );
        assert!(cache.get(&key(4, "d")).is_some());
    }

    /// The entries never pass the count, whatever their bytes: many small
    /// markups leave the least recently used first, and a hit keeps one.
    #[test]
    fn the_cache_holds_at_most_its_entry_count() {
        let mut cache = Cache::new(1 << 20, 1 << 19, 3);
        for row in 1..=3 {
            cache.put(key(row, "a"), markup_of(1));
        }
        assert!(cache.get(&key(1, "a")).is_some(), "a hit");
        cache.put(key(4, "a"), markup_of(1));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.bytes(), 3 * Cache::cost(&key(1, "a"), &markup_of(1)));
        assert!(
            cache.get(&key(2, "a")).is_none(),
            "the least recently used left"
        );
        for row in [1, 3, 4] {
            assert!(cache.get(&key(row, "a")).is_some(), "row {row} stayed");
        }
    }

    /// A markup over the largest kept is not kept, and leaves the others.
    #[test]
    fn a_markup_over_the_largest_is_not_kept() {
        let mut cache = Cache::new(1 << 20, 4096, 100);
        cache.put(key(1, "a"), markup_of(100));
        cache.put(key(2, "b"), markup_of(4097));
        assert!(cache.get(&key(2, "b")).is_none());
        assert!(cache.get(&key(1, "a")).is_some());
        assert_eq!(cache.len(), 1);
    }

    /// A key that differs in any part misses: the account, the row, or the
    /// blob a markup was made from.
    #[test]
    fn every_part_of_the_key_tells_entries_apart() {
        let mut cache = Cache::new(1 << 20, 1 << 19, 100);
        cache.put(key(1, "a"), Some("<p>a</p>".to_string()));
        let mut other_account = key(1, "a");
        other_account.account = "lmu".to_string();
        let mut with_html = key(1, "a");
        with_html.html = Some("h".to_string());
        for miss in [key(2, "a"), key(1, "b"), other_account, with_html] {
            assert!(cache.get(&miss).is_none(), "{miss:?}");
        }
        assert_eq!(cache.get(&key(1, "a")), Some(Some("<p>a</p>".to_string())));
    }

    /// Putting a key again replaces its entry and its bytes.
    #[test]
    fn putting_a_key_again_replaces_it() {
        let mut cache = Cache::new(1 << 20, 1 << 19, 100);
        cache.put(key(1, "a"), markup_of(10));
        cache.put(key(1, "a"), markup_of(20));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes(), Cache::cost(&key(1, "a"), &markup_of(20)));
    }

    /// Forgetting an account drops its entries and their bytes, and leaves
    /// every other account's.
    #[test]
    fn forgetting_an_account_drops_its_entries_only() {
        let mut cache = Cache::new(1 << 20, 1 << 19, 100);
        let mut other = key(1, "a");
        other.account = "lmu".to_string();
        cache.put(key(1, "a"), markup_of(10));
        cache.put(other.clone(), markup_of(10));
        cache.put(key(2, "b"), markup_of(10));
        cache.forget_account("tum");
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes(), Cache::cost(&other, &markup_of(10)));
        assert!(cache.get(&key(1, "a")).is_none());
        assert!(cache.get(&key(2, "b")).is_none());
        assert!(cache.get(&other).is_some());
        cache.put(key(3, "c"), markup_of(10));
        assert_eq!(cache.len(), 2, "the slots freed are used again");
    }

    /// Over a long run of puts and gets on more keys than the cache holds,
    /// it answers what a plain list in recency order answers: the linked
    /// slots, the free ones reused and the index stay in step.
    #[test]
    fn the_recency_order_matches_a_plain_list() {
        let mut cache = Cache::new(1 << 20, 1 << 19, 7);
        let mut model: Vec<(i64, usize)> = Vec::new();
        let mut seed = 0x2545_f491_u64;
        for _ in 0..5000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let row = (seed % 20) as i64;
            let size = (seed >> 8) as usize % 50;
            let at = model.iter().position(|(r, _)| *r == row);
            if seed & 0x100 == 0 {
                let want = at.map(|at| model.remove(at));
                if let Some(entry) = want {
                    model.push(entry);
                }
                let got = cache.get(&key(row, "a"));
                assert_eq!(got, want.map(|(_, size)| markup_of(size)), "get {row}");
            } else {
                if let Some(at) = at {
                    model.remove(at);
                }
                if model.len() == 7 {
                    model.remove(0);
                }
                model.push((row, size));
                cache.put(key(row, "a"), markup_of(size));
            }
            assert_eq!(cache.len(), model.len());
            let bytes: usize = model
                .iter()
                .map(|(row, size)| Cache::cost(&key(*row, "a"), &markup_of(*size)))
                .sum();
            assert_eq!(cache.bytes(), bytes);
        }
    }
}
