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
//! `body` blob, which the markup does not come from.
//!
//! The cache is bounded in bytes ([`BUDGET`]); a markup larger than
//! [`LARGEST`] is never kept, so one large message cannot empty it of every
//! other, and the least recently used entries leave first.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use crate::store::{read, BlobStore, Store};

/// The bytes the cache holds at most, markup and keys.
pub(super) const BUDGET: usize = 16 << 20;

/// The largest markup kept: half the budget, which is also the inline limit of
/// `message.html` (`mp_protocol::rendition::MAX_INLINE_HTML_BYTES`).
pub(super) const LARGEST: usize = BUDGET / 2;

/// What an entry answers for: one row of one account, as the blobs it read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    account: String,
    row: i64,
    html: Option<String>,
    raw: Option<String>,
}

impl Key {
    fn cost(&self) -> usize {
        self.account.len()
            + self.html.as_deref().map_or(0, str::len)
            + self.raw.as_deref().map_or(0, str::len)
            + std::mem::size_of::<Key>()
    }
}

/// The entries, most recently used last, and the bytes they hold.
pub(super) struct Cache {
    budget: usize,
    largest: usize,
    entries: VecDeque<(Key, Option<String>)>,
    bytes: usize,
}

impl Cache {
    pub(super) const fn new(budget: usize, largest: usize) -> Cache {
        Cache {
            budget,
            largest,
            entries: VecDeque::new(),
            bytes: 0,
        }
    }

    fn cost(key: &Key, markup: &Option<String>) -> usize {
        key.cost() + markup.as_deref().map_or(0, str::len)
    }

    /// The markup kept for `key`, which becomes the most recently used.
    fn get(&mut self, key: &Key) -> Option<Option<String>> {
        let at = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(at)?;
        let markup = entry.1.clone();
        self.entries.push_back(entry);
        Some(markup)
    }

    /// Keep `markup` for `key`, dropping the least recently used entries
    /// until it fits; a markup over the largest kept is not kept.
    fn put(&mut self, key: Key, markup: Option<String>) {
        if let Some(at) = self.entries.iter().position(|(k, _)| *k == key) {
            if let Some((k, m)) = self.entries.remove(at) {
                self.bytes -= Self::cost(&k, &m);
            }
        }
        let cost = Self::cost(&key, &markup);
        if markup.as_deref().map_or(0, str::len) > self.largest || cost > self.budget {
            return;
        }
        while self.bytes + cost > self.budget {
            let Some((k, m)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= Self::cost(&k, &m);
        }
        self.bytes += cost;
        self.entries.push_back((key, markup));
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

static CACHE: Mutex<Cache> = Mutex::new(Cache::new(BUDGET, LARGEST));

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
        let mut cache = Cache::new(3 * entry, 2 * entry);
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

    /// A markup over the largest kept is not kept, and leaves the others.
    #[test]
    fn a_markup_over_the_largest_is_not_kept() {
        let mut cache = Cache::new(1 << 20, 4096);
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
        let mut cache = Cache::new(1 << 20, 1 << 19);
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
        let mut cache = Cache::new(1 << 20, 1 << 19);
        cache.put(key(1, "a"), markup_of(10));
        cache.put(key(1, "a"), markup_of(20));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bytes(), Cache::cost(&key(1, "a"), &markup_of(20)));
    }
}
