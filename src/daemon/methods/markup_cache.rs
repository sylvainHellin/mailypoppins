//! The renditions of the messages a reader opened last, so that asking for
//! the same message's HTML again reads no blob and parses nothing (D4).
//!
//! A reader asks for one message's rendition more than once: the desktop
//! reader reloads its frame when the remote-image policy changes or when it
//! comes back to a message, and the TUI's `b` binding materialises it again.
//! Each time, an IMAP row's markup came out of a parse of its raw message,
//! which is a read of up to a 10 MiB blob, a hash check of it and a MIME
//! parse, and a markup that shows images by `cid:` read their blobs, or the
//! raw message again, to answer the rendition the last call answered.
//!
//! What is kept is the rendition with its inline images embedded and its
//! charset declared, before the CSP tag: the CSP follows the live
//! `[reader] remote_images` (PERSO-352), so it is applied on every call.
//!
//! An entry is keyed by the account, the row, and the hashes of the row's
//! `html` and `raw` blobs, which the caller reads from the store on every
//! call. The markup is a function of those blobs' bytes, and a blob's hash is
//! the hash of its bytes, so an entry cannot answer for other bytes than the
//! ones it was made from: a row deleted and its id given to another message,
//! another account's row under the same id, or a store replaced by an account
//! reload all name other hashes and miss. A markup that names `cid:` depends
//! as well on the row's inline references, the attachment blobs it embeds by
//! hash and `Content-ID` ([`read::inline_references`]): the entry keeps the
//! list it was made from, and a hit reads the list again, two queries and no
//! blob, and is taken only when it is unchanged, so the inline backfill or a
//! changed reference rebuilds the rendition. A body fetch (PERSO-205) writes
//! the `body` blob, which the rendition does not come from. A configuration
//! reload that removes an account drops its entries ([`forget_account`]).
//!
//! The cache is bounded in bytes ([`BUDGET`]) and in entries ([`MOST`]); an
//! entry larger than [`LARGEST`] is never kept, so one large message cannot
//! empty it of every other, and the least recently used entries leave first.
//! A lookup is one hash-map probe and the recency order a linked list of
//! slots, so a call costs the same with one entry kept as with [`MOST`].

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use crate::store::read::{self, InlineReference};
use crate::store::{BlobStore, Store};

/// The bytes the cache holds at most, renditions and keys.
pub(super) const BUDGET: usize = 16 << 20;

/// The largest entry kept: half the budget, which is also the inline limit of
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

/// What a rendition depends on beside the blobs its key names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Inline {
    /// The markup names no `cid:`, so no inline reference changes it.
    Unused,
    /// The inline references as they were listed when it was made; `None`
    /// is a row whose references were not classified yet.
    Listed(Option<Vec<InlineReference>>),
}

/// One rendition as it is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    /// The rendition before its CSP tag, or `None` for a row with no markup,
    /// which is kept as well: a plain-text message asked for its HTML again
    /// is refused without a second parse.
    markup: Option<String>,
    /// The blobs the rendition was made from.
    pinned: Vec<String>,
    inline: Inline,
}

impl Entry {
    /// The bytes of its strings and of the references it holds.
    fn bytes(&self) -> usize {
        let references = match &self.inline {
            Inline::Listed(Some(references)) => references
                .iter()
                .map(|r| {
                    std::mem::size_of::<InlineReference>()
                        + r.filename.as_deref().map_or(0, str::len)
                        + r.hash.len()
                        + r.content_id.len()
                })
                .sum(),
            _ => 0,
        };
        self.markup.as_deref().map_or(0, str::len)
            + self
                .pinned
                .iter()
                .map(|hash| std::mem::size_of::<String>() + hash.len())
                .sum::<usize>()
            + references
    }
}

/// The end of the recency list.
const NONE: usize = usize::MAX;

/// One entry, between the one used just before it and the one used just
/// after.
struct Slot {
    key: Arc<Key>,
    entry: Entry,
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

    fn cost(key: &Key, entry: &Entry) -> usize {
        key.cost() + entry.bytes()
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
        self.bytes -= Self::cost(&slot.key, &slot.entry);
    }

    /// The entry kept for `key`, which becomes the most recently used.
    fn get(&mut self, key: &Key) -> Option<Entry> {
        let at = *self.index.get(key)?;
        self.unlink(at);
        self.link_newest(at);
        Some(self.slot(at).entry.clone())
    }

    /// Keep `entry` for `key`, dropping the least recently used entries
    /// until it fits in the bytes and the count; an entry over the largest
    /// kept is not kept.
    fn put(&mut self, key: Key, entry: Entry) {
        if let Some(&at) = self.index.get(&key) {
            self.remove(at);
        }
        let cost = Self::cost(&key, &entry);
        if entry.bytes() > self.largest || cost > self.budget || self.most == 0 {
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
            entry,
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

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    // A panic while the lock was held leaves entries that were each whole
    // when put: the cache stays usable.
    CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The rendition of `row` of `account` before its CSP tag, with the hashes of
/// the blobs it was made from, kept for the next call that finds the same
/// blobs and the same inline references in `store`.
///
/// The markup is the one [`read::html_of`] answers, its `cid:` images
/// embedded out of the stored attachment blobs by the `Content-ID` ingest
/// recorded (PERSO-165), since a Graph row has no raw message to find them
/// in. The raw message is parsed for them only when the stored blobs gave no
/// image: a row an older build stored, whose references the backfill has not
/// classified yet, or one whose references name no inline image.
///
/// `None` when the row has no markup. The first hash is the `html` blob's
/// when there is one, otherwise the raw message's. A rendition made while a
/// blob it named could not be read, or while the store could not list the
/// inline references, is not kept: the file can come back under the same
/// hash and the key would not change.
pub(super) fn rendition_of_row(
    account: &str,
    store: &Store,
    blobs: &BlobStore,
    row: i64,
) -> (Option<String>, Vec<String>) {
    let key = key_of(account, store, row);
    if let Some(kept) = kept(&key, store) {
        return kept;
    }
    // The reads and the parse run outside the lock, so a 10 MiB parse holds
    // up no other reader's hit.
    let (entry, whole) = render(store, blobs, row, key.html.as_deref(), key.raw.as_deref());
    if whole {
        cache().put(key, entry.clone());
    }
    (entry.markup, entry.pinned)
}

/// [`rendition_of_row`] out of the cache alone, which reads the store and no
/// blob: `None` when no current rendition of `row` is kept, and the caller
/// then reads and parses the row where a long read may run.
pub(super) fn kept_of_row(
    account: &str,
    store: &Store,
    row: i64,
) -> Option<(Option<String>, Vec<String>)> {
    kept(&key_of(account, store, row), store)
}

/// The key `row` of `account` has in `store` now, as the blobs it names.
fn key_of(account: &str, store: &Store, row: i64) -> Key {
    Key {
        account: account.to_string(),
        row,
        html: read::blob_hash_of_kind(store, row, "html"),
        raw: read::blob_hash_of_kind(store, row, "raw"),
    }
}

/// The rendition kept under `key`, when the inline references it embedded
/// are still the ones `store` lists.
fn kept(key: &Key, store: &Store) -> Option<(Option<String>, Vec<String>)> {
    let kept = cache().get(key)?;
    let current = match &kept.inline {
        Inline::Unused => true,
        Inline::Listed(listed) => {
            read::inline_references(store, key.row).is_ok_and(|references| references == *listed)
        }
    };
    current.then_some((kept.markup, kept.pinned))
}

/// [`rendition_of_row`] without the cache, with whether every read it made
/// was whole.
fn render(
    store: &Store,
    blobs: &BlobStore,
    row: i64,
    html: Option<&str>,
    raw: Option<&str>,
) -> (Entry, bool) {
    let (markup, mut whole) = read::html_of_read(blobs, row, html, raw);
    let Some(markup) = markup else {
        let entry = Entry {
            markup: None,
            pinned: Vec::new(),
            inline: Inline::Unused,
        };
        return (entry, whole);
    };
    // The `html` blob when there is one; otherwise the markup came out of the
    // raw message and it is the raw blob that must stay.
    let mut pinned: Vec<String> = html.or(raw).map(str::to_string).into_iter().collect();
    if !markup.to_ascii_lowercase().contains("cid:") {
        let entry = Entry {
            markup: Some(crate::parse::ensure_utf8_charset(&markup)),
            pinned,
            inline: Inline::Unused,
        };
        return (entry, whole);
    }
    let references = read::inline_references(store, row).unwrap_or_else(|e| {
        log::warn!("[daemon] reading the inline images of message {row}: {e:#}");
        whole = false;
        None
    });
    let stored = references
        .as_deref()
        .map(|references| read::inline_images_of(blobs, row, references));
    let markup = match stored {
        Some((images, hashes, readable)) if !images.is_empty() => {
            whole &= readable;
            for hash in hashes {
                if !pinned.contains(&hash) {
                    pinned.push(hash);
                }
            }
            crate::parse::embed_inline_images(&markup, &images)
        }
        stored => {
            whole &= stored.is_none_or(|(_, _, readable)| readable);
            match raw.map(|hash| (hash, read::read_blob(blobs, row, hash))) {
                Some((hash, Some(bytes))) => {
                    // The inline-image scan parsed the raw message, so the
                    // rendition stands on two blobs rather than one.
                    if !pinned.iter().any(|kept| kept == hash) {
                        pinned.push(hash.to_string());
                    }
                    let images = crate::parse::inline_images(&bytes, &markup);
                    crate::parse::embed_inline_images(&markup, &images)
                }
                Some((_, None)) => {
                    whole = false;
                    markup
                }
                None => markup,
            }
        }
    };
    let entry = Entry {
        markup: Some(crate::parse::ensure_utf8_charset(&markup)),
        pinned,
        inline: Inline::Listed(references),
    };
    (entry, whole)
}

/// Drop every entry of `account`, which a configuration reload removed.
///
/// An entry of a removed account would never be hit again, since a store made
/// for an account added back under the name names other hashes, but it would
/// hold its bytes until newer entries pushed it out.
pub(crate) fn forget_account(account: &str) {
    cache().forget_account(account);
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
    let entry = Entry {
        markup: Some(markup.to_string()),
        pinned: vec![raw.to_string()],
        inline: Inline::Unused,
    };
    cache().put(key, entry);
}

/// The entries kept for `account`.
#[cfg(test)]
pub(crate) fn entries_of(account: &str) -> usize {
    cache()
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

    fn markup_of(bytes: usize) -> Entry {
        Entry {
            markup: Some("x".repeat(bytes)),
            pinned: Vec::new(),
            inline: Inline::Unused,
        }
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

    /// An entry over the largest kept is not kept, and leaves the others.
    #[test]
    fn an_entry_over_the_largest_is_not_kept() {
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
        let kept = Entry {
            markup: Some("<p>a</p>".to_string()),
            pinned: vec!["a".to_string()],
            inline: Inline::Listed(Some(Vec::new())),
        };
        cache.put(key(1, "a"), kept.clone());
        let mut other_account = key(1, "a");
        other_account.account = "lmu".to_string();
        let mut with_html = key(1, "a");
        with_html.html = Some("h".to_string());
        for miss in [key(2, "a"), key(1, "b"), other_account, with_html] {
            assert!(cache.get(&miss).is_none(), "{miss:?}");
        }
        assert_eq!(cache.get(&key(1, "a")), Some(kept));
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
