# Lessons learned

Non-obvious gotchas, regressions, and hard-won fixes that are easy to forget. Append a new entry whenever you spend more than ~30 minutes discovering something that was not obvious from the code.

Format: short imperative title, one-paragraph description, and (when useful) a code reference.

## `cargo install --path .` leaves a stale `email` binary after the `mp` rename

The CLI binary was renamed `email` -> `mp` (ticket #0022). `cargo install --path .` installs `~/.cargo/bin/mp` but does **not** remove the previously installed `~/.cargo/bin/email`, so a stale old binary lingers and shadows nothing but confuses `which email`. On this dev machine the fix is a symlink so old muscle memory / scripts keep working: `rm -f ~/.cargo/bin/email && ln -s mp ~/.cargo/bin/email` (relative target, resolves within `~/.cargo/bin`). This is a local convenience only: it is not created by any install step and does not ship anywhere. The Cargo package/library were also renamed to `mailypoppins` later, in the same ticket, so imports read `use mailypoppins::...`.

## Renaming the Cargo package needs one `cargo install --path . --force`

`cargo install` tracks what it installed by *package* name, not binary name, so after `email` -> `mailypoppins` (#0022) the documented `cargo install --path .` fails with "binary `mp` already exists in destination as part of `email v0.8.0`". One `--force` fixes it permanently: the `.crates.toml` entry is rewritten and plain `cargo install --path .` works from then on. Worth knowing before assuming the build is broken.

## Renaming the Cargo package renames every `insta` snapshot file

`insta` keys snapshot filenames on the crate name, so `email` -> `mailypoppins` (#0022) turned all 11 committed `.snap` files into misses and wrote 11 `.snap.new` beside them, in `src/snapshots/` and `src/tui/ui/snapshots/`. Do not answer that with `cargo insta accept`: it re-derives the goldens from the code being changed, which is exactly the review a golden frame exists to force. `git mv` each `email__*.snap` to `mailypoppins__*.snap`, then diff the pending `.snap.new` against it ignoring the `assertion_line:` header and confirm every pair is identical before deleting the `.new` files. If a pair is not identical, the rename was not the only thing that changed.

## The config directory move is a location change, not a data migration

The "no migration paths until v1.0" invariant blocked the `~/.config/email` -> `~/.config/mailypoppins` rename for a long time (#0022). It should not have: the invariant is scoped to data formats, secret storage and wire protocols, and a directory rename reads not one byte inside the directory. `config::migrate_legacy_config_dir()` is one `fs::rename` at startup, which is what makes it idempotent and concurrency-safe for free (the loser of a race gets `ENOENT`, and old-absent plus new-present is success). The part worth copying elsewhere is what it refuses to do: there is no read fallback to the old path. A client that quietly keeps reading the old location when the move fails never finishes the move, and every later release has to keep carrying both paths.

## HTML charset must be injected before saving

Incoming HTML bodies are saved as raw bytes from the server. Browsers default to latin-1 when no charset is declared, breaking umlauts and other non-ASCII characters. Always inject `<meta charset="UTF-8">` before writing to disk -- see `ensure_utf8_charset()` in `parse.rs`.

## The `<!-- mp:quote -->` marker (legacy `{{SIGNATURE}}`) is the quote boundary

Reply and forward drafts carry `<!-- mp:quote -->` (`draft::QUOTE_MARKER`) between the reply area and the quoted conversation; drafts written before PERSO-114 carry `{{SIGNATURE}}` there instead.
`markdown_to_html` splits on it at send time so the companion rich-HTML quote is spliced below the reply. Do not remove it: without it the quote falls to end-of-body and the rich companion HTML is dropped.
Every reader goes through `draft::is_quote_marker_line` and the helpers around it (`find_quote_marker`, `normalize_quote_markers`, `strip_quote_markers`), never a hand string compare, so both forms keep working.
As an HTML comment on its own line the marker ends the paragraph above it in CommonMark, which is why `markdown_to_html` rewrites the old marker to the new one before rendering.
Since #0099 the marker no longer carries the signature. The signature is a per-account Markdown snippet (`config::resolve_signature_markdown`) appended to the draft body *at creation*, above the placeholder for reply/forward and after the body for a new draft, so it is visible and editable. To avoid a double signature, `SendContext.signature` is `None` for draft sends; direct sends and invites keep the send-time append because they have no editable draft. Do not re-populate `SendContext.signature` from config for a draft send.

## Send account is resolved by `from:` address, not active TUI account

At send time, the draft's `from:` field is matched against each account's `default_from` to select the correct SMTP/IMAP/Graph config. Implemented in `resolve_send_account()` in `tui/helpers.rs`. Draft-creation commands (reply, forward, new) auto-insert the active account's `default_from`, but a user could in principle send a draft authored from a different account, and the right config must be used.

## Sent folder dedup uses Message-ID, never UID

Sent `.md` files store `message_id` in frontmatter. Sync skips uploading emails already present on the server by Message-ID. The Sent directory is also never reconciled -- locally-authored files are the source of truth. UIDs are unstable across SELECTs and unusable for dedup across sessions.

## Reconciliation is INBOX + Archive only

Only INBOX and Archive participate in server-driven reconciliation (move/delete detection). Sent is excluded by design (see above). Drafts and other mailboxes are local-only or fetch-only.

## Quoted display names with commas break naive splitting

`"Doe, Jane" <addr>` historically broke send/validate because `.split(',')` split inside the quoted name. Use `split_addresses()` from `parse.rs` for any address-list parsing. Don't reach for `.split(',')` on email headers.

## STARTTLS requires a fake greeting

`async_imap` expects an IMAP greeting line on connect. Plain TCP STARTTLS connections (e.g. Proton Bridge on port 1143) don't have one until after the upgrade. The `ImapStream` wrapper in `imap_client/mod.rs` injects a fake greeting so `async_imap` can negotiate. Implicit-TLS connections (port 993) bypass this.

## Self-signed certificates need `accept_invalid_certs` per account

Proton Bridge ships with a self-signed cert. Both IMAP and SMTP code paths honour an `accept_invalid_certs` flag per account. Don't disable cert validation globally -- keep it per-account. Since the S2 hardening, the flag is additionally restricted to loopback hosts (`localhost` / `127.0.0.0/8` / `::1`) via `ensure_invalid_certs_allowed` in `src/config.rs`; setting it for a remote host is a hard error at connect time.

## Inline images count as attachments

A MIME part with `Content-Disposition: inline` and a filename (PDF, image, etc.) is still an attachment for our purposes. `is_attachment_part()` in `parse.rs` treats inline non-text parts with a filename as attachments so the paperclip icon and `o`/`O` actions work. Earlier versions only matched explicit `attachment` disposition or inline `image/*`.

## BCC-only emails are valid

Frontmatter validation requires at least one of `to`, `cc`, `bcc` to be non-empty. `to` is `Option<String>` with `#[serde(default)]`. Don't reintroduce a non-optional `to` field.

## Forwarded-attachment paths break when the source email is archived

`create_forward_draft` resolves attachment paths to absolute paths at draft creation time (`src/draft.rs:262-278`). If the source email is then moved from `inbox/` to `archive/`, the hardcoded paths in the draft frontmatter become stale and `send` fails with "Failed to read attachment". Tracked as an open ticket; do not silently break this when refactoring draft creation.

## `cargo install --path .` is required after every change

The user's `email` binary is the installed one, not `target/debug/email`. A code change that builds and tests green is invisible to the running TUI / CLI until you reinstall. This was historically gated behind a codesign script (`./scripts/install.sh`) for keychain ACL stability; the encrypted-file secrets backend removed that need, so plain `cargo install --path .` is canonical again.

## `mailbox_states` must persist to disk, not live only in memory

`AccountState.mailbox_states` (per-role `uid_validity` / `uid_next` /
`exists`) was originally rebuilt every TUI launch, so the first quick
sync fell through to a full Message-ID reconcile (~14 s on a busy IMAP
server). The cache is now written to `<account_dir>/mailbox-states.json`
after every successful Fetch / Sync and reloaded in `AccountState::new`,
making the cold-start sync <2 s. A corrupt or missing file degrades
silently to an empty map -- the worst case is one extra full reconcile,
so we never block startup on cache I/O. Implemented in #0002.

## Adding new files in dotfiles requires a restow

Fish functions, Claude commands/skills, and similar live in `~/dotfiles/<package>/` and are linked into place by GNU Stow. After adding a *new file* to a stow package, run `cd ~/dotfiles && stow -R <package>`. Editing an existing symlinked file is fine -- no restow needed.

## `tokio::runtime::Runtime::new()` panics inside `#[tokio::main]`

Main is `#[tokio::main]`, so a tokio runtime is always live by the time any sync code runs. Calling `tokio::runtime::Runtime::new()` then `rt.block_on(...)` panics with "Cannot start a runtime from within a runtime." Sync sites that need to drive an async future must use `config_cmd::helpers::run_async_blocking`, which detects the existing runtime and spawns a fresh one in a separate OS thread (modelled on `oauth2::load_or_refresh_token_blocking`). The bug went undetected for months because the affected code paths were the wizard's IMAP/SMTP/Graph test calls, which never ran in `cargo test`.

## Attachment paths in drafts must reference the per-account stable mirror

The per-mailbox `<mailbox>/<stem>_attachments/<file>` path follows the email when reconcile detects an inbox -> archive move on the server, so any draft created before the move ends up with stale frontmatter and `mp send` fails with `Failed to read attachment`. Each fetched attachment is therefore also hardlinked into `<account>/attachments/<sanitized-message-id>/` (copy fallback on filesystems that disallow hardlinks). `create_forward_draft` writes those stable paths and lazy-hydrates the mirror for emails fetched before the scheme existed. Cleanup happens in `reconcile_local_files` only when the email vanishes from every synced mailbox -- never on dedup or move (the surviving copy still references the same Message-ID). Helpers live in `src/parse.rs`: `sanitize_message_id_for_path`, `stable_attachments_dir`, `link_or_copy`, `account_dir_for_email`. See ticket #0006.

## Display names with non-atext characters break lettre's `Mailbox` parser

Lettre's `Mailbox::from_str` is a strict RFC 5322 parser: a display name must be either an `atom` (atext only) or a `quoted-string`. Real senders routinely violate this -- TUM mailing lists like `CCBE_Researchers [TUBVCMS] <researchers.ccbe@ed.tum.de>` ship unquoted `[`/`]`, and unquoted commas in `Last, First <addr>` are also common. `send::normalize_address_for_smtp` auto-quotes display names whose characters fall outside RFC 5322 atext + FWS + `.`, escaping inner `\` and `"` per the quoted-string rules. Bare addresses, atext-only names, and already-quoted names pass through unchanged. Tests live in `src/send.rs` under `normalize_*`.

`send_email` parses each address **twice** for different purposes and both sites must use the normalizer:

1. Once per role to build the message *headers* via `Message::builder().to(mbox)/.cc(mbox)/.bcc(mbox)`, plus `from` and `reply_to`.
2. Once per recipient inside the per-recipient `RCPT TO` loop to extract `mbox.email` for the SMTP `Envelope`.

`validate_draft` does the same parse a third time for pre-flight checks. Forgetting any one of them produces a confusing failure mode: validation passes, headers build cleanly, but the offending recipient silently fails at envelope time and the TUI surfaces only `Partial: N/M succeeded` -- the actual `Invalid address '...': Invalid input` line lives in the daily log under `<data_dir>/logs/`. The first fix only patched validation + header build; the envelope loop was caught by a follow-up bug report. Regression test: `normalize_extracts_email_via_mailbox_for_envelope`.

## The HTML rendition's CSP names what it allows, and `<meta http-equiv=refresh>` is outside CSP

The browser rendition of a message gets a `<meta http-equiv="Content-Security-Policy">` tag (`inject_csp_meta` in `crates/mp-core/src/parse.rs`) so that opening it from disk cannot run scripts or load remote tracking pixels. The policy (`csp_policy` beside it) is `default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'`: `embed_inline_images` rewrites every `cid:` reference to a `data:` URI before the file is written, so no `file:` source is needed, and `form-action` and `base-uri` do not fall back to `default-src`, so they have to be named. With `[reader] remote_images = true` in `config.toml` (PERSO-352) `img-src` is `data: https:` and every other directive is the same, so images load from any `https:` host the mail names while `http:` images stay blocked; each request tells that host the time, the reader's IP address and the User-Agent, and since inline CSS is allowed and `img-src` governs CSS `url()`, a media query or a `:hover` rule also reports the window size, the colour scheme or the pointer by which image it fetches. A `<meta http-equiv="refresh">` would navigate the tab to a remote URL whatever the CSP says, so `strip_refresh_and_csp_meta` removes every such tag together with the sender's CSP meta tags: `strip_meta_refresh` takes a pass, again until one removes nothing, then the CSP stripping takes one, and the two alternate until neither finds a tag, since a refresh tag split around a CSP tag is whole only once that tag is gone (PERSO-353). At most eight passes may remove a tag; a mail still shedding one in the eighth has the `<` of every `<meta` left in it written as `&lt;`, and gets the policy and a UTF-8 declaration of `inject_csp_meta`'s own at the very start, ahead of a doctype (PERSO-354). The rendition is then handed to `open` on macOS and `xdg-open` elsewhere, spawned with null stdio and never waited on, because the TUI calls it from its draw loop and anything the opener prints would land on a raw-mode screen.

## Never find an HTML injection point by searching for `<head>` in attacker-controlled HTML

The first version of `inject_csp_meta` located the insertion point via `lower.find("<head>")`. A hostile email can hide an earlier `<head>` inside a comment (`<!--<head>-->`) or an attribute value (`data-x="<head>"`), so the security-critical tag lands where the browser never parses it as head content: the CSP is silently neutralized. The robust zero-dependency fix is to *prepend* the `<meta>` at the very start of the document (after a leading doctype, to preserve standards mode, or ahead of it for a mail past the stripping's pass limit): per the HTML tree-construction spec, a `<meta>` seen before any `<head>`/`<body>` start tag is hoisted into the implicitly created `<head>` before any attacker-controlled bytes are parsed, and a later explicit `<head>` start tag is ignored. Searching remains acceptable only where a spoofed match is harmless (e.g. `ensure_utf8_charset`, worst case mojibake).

## `to_lowercase()` byte offsets are invalid in the original string

`str::to_lowercase()` can change byte length -- 'İ' (U+0130, 2 bytes) lowercases to "i\u{307}" (3 bytes) -- so a byte offset found in the lowercased copy misaligns in the original: wrong insertion point at best, panic on a non-char-boundary slice at worst (`byte index N is not a char boundary`). On attacker-controlled input (email HTML) that panic is a remote sync-crash DoS. For case-insensitive substring search that yields offsets valid in the source string, compare byte windows with `eq_ignore_ascii_case` (see `find_ascii_ci` in `crates/mp-core/src/parse.rs`) -- never lowercase the whole string for offset math.

## Sync "did anything change?" cannot be derived from saved/moved/removed counts

`SyncResult.saved/moved/removed` undercount local mutations: read-status reconciliation rewrites `read:` frontmatter without touching any of them (`read_updated` is separate), and the CLI dedup pass deletes files counted only in `deduped`. The TUI's post-fetch cache invalidation therefore keys off `SyncResult.touched_dirs` -- the set of local mailbox directories the sync actually modified -- which every mutation site in `sync_mailboxes` (IMAP) and `sync_mailboxes_graph` must insert into: email saves, read-flag updates, dedup, and reconciliation (a move inserts *both* source and destination). If you add a new mutation to either orchestrator, add its directory to `touched_dirs` or the TUI will keep serving a stale cache for that mailbox. Error paths that may have partially written (Graph save/read-status failures) insert conservatively; a failed fetch sends `touched_dirs: None`, which the handler treats as "unknown -- invalidate everything".

## Background mailbox loads need a generation counter, not just index checks

Moving `load_emails` off the UI thread (P1 step 2) looks like a pure "compare account/mailbox indices on arrival" problem, but two subtler races make index equality insufficient. (1) **Optimistic mutations**: archive/delete remove the entry from `app.emails` *before* the server confirms; a directory walk that started before the file actually moved would resurrect the removed email when its result lands -- indices still match, so only a generation bump in `remove_selected_from_list{,_batch}` catches it. (2) **Reload storms**: successive reloads of the *same* mailbox (fetch result + editor return) can complete out of order; the older walk's snapshot must not clobber the newer one. `App::mailbox_load_generation` is bumped on every `request_mailbox_load` and every optimistic mutation; `BgResult::MailboxLoaded` is applied only when indices *and* generation match (`mailbox_loaded_is_current` in `src/tui/bg.rs`). Stale results also must NOT populate `email_cache` -- the slot stays `None` so the next visit reloads. Related ordering trap: in `Action::EditCurrent` the `MarkAsRead` that rides on the open must land *before* `reload_current_mailbox`, otherwise the background walk can read the file before the read-flag write and the fresh list briefly shows it unread again.

## Arc-cached email lists: release the cache slot's strong ref before `Arc::make_mut`

The P2 refactor shares one `Arc<Vec<EmailEntry>>` between `App::emails` and the active `email_cache` slot. The naive mutation pattern -- `Arc::make_mut(&mut self.emails)` while the slot still holds a clone -- deep-copies the whole Vec on *every* mutation, because the strong count is always ≥ 2. `App::with_emails_mut` therefore takes the slot out first (dropping its strong ref), runs `Arc::make_mut` (now usually strong count 1 → in-place mutation), and puts a fresh `Arc::clone` back afterwards. A residual copy still happens right after `save_to_account` mirrors the cache into `AccountState` (strong count 2 via the mirror), which is at most one clone per account switch -- acceptable. Two invariant traps: (1) if the slot was `None` (invalidated / background load in flight) it must STAY `None`, otherwise a stale in-memory list gets promoted back into the cache; (2) `App::visible` (the filtered index view) holds indices into `emails`, so every structural mutation or reassignment of `emails` must be followed by `rebuild_visible()` or the view dangles -- `selected_email()` guards with `.get()` but the cursor/row mapping would silently go wrong.

## Bidirectional read-status sync: server snapshots go stale in flight, and coverage windows must not shrink

Ticket #0004 ("read status resets after fetch; \Seen sync unreliable") turned out to be three independent bugs. (1) **Snapshot clobber**: sync captures server `\Seen`/`isRead` flags in pass 1, then applies them to local frontmatter seconds later; any local mark made *during* that window (the mark that rides on an open, `m` -- exactly what a user does while a startup auto-fetch or IDLE-triggered sync runs) was silently reverted to the older server state. The fix is a snapshot-staleness guard, **not** a 3-way merge: `sync_local_read_flags{,_with_index}` takes a `snapshot_cutoff` captured *before* the server read, and skips any file whose mtime is at-or-after `cutoff - 1s` (slack for coarse filesystem mtime granularity; erring toward skipping is safe, the file just converges next sync). The skipped file's own local→server propagation is already in flight, so state converges. If both-sides-changed-while-the-app-was-closed conflicts ever matter, the upgrade path is tracking last-synced state per message (true 3-way merge) -- deliberately not built now to avoid a new persistent format. (2) **Probe fast path shrank flag coverage to 10 messages**: the adaptive probe returned early when the newest 10 UIDs were all known, so with no new mail (the common case) webmail read/unread changes on anything older never reached local files. Pass 1 header+FLAGS over the full 100-message window costs ~10 KB; the probe's saving was one small FETCH, so it was removed rather than patched -- if you reintroduce a probe, it may only skip pass **2** (bodies), never pass 1's flag collection. (3) **Graph path substring-matched read state**: `content.contains("read: true")` matched body text too (any email *quoting* that string could never sync unread→read) and diverged from the IMAP path's frontmatter parser; both backends now share the same frontmatter-aware, cutoff-guarded helper. Regression seam: `sync_local_read_flags` is the single choke point both orchestrators feed (IMAP pass-1 flags, Graph `fetch_message_ids`), so `tests/sync_integration.rs` covers both backends by testing it directly.

## In-place YAML frontmatter rewriting (2026-07-11)

Rewriting individual frontmatter keys in place (`rewrite_draft_recipients`, `src/draft.rs`) is subtler than line replacement: a key's value can be a block scalar (`>`/`|`) whose continuation lines are indented AND may contain interior blank lines — all of it must be consumed when replacing the key, or the leftovers make the whole frontmatter unparseable. Match managed keys at zero indentation only (nested keys under other mappings must not match), and write via temp-sibling + rename (`write_atomic`) so a mid-write failure never truncates the draft. Two adversarial review rounds were needed to get this right; the regression tests in `src/draft.rs` (folded/literal/interior-blank/CRLF/nested-key) are the spec.

## iMIP CANCEL/update: identity is `(UID, RECURRENCE-ID)`, the version chain is `(SEQUENCE, DTSTAMP)`, and neither is a delete (2026-08-11)

Ticket #0031, receive side. Five traps, all of them cheap to get wrong and expensive to notice.

(1) **A CANCEL is a tombstone, not a delete.** Deleting the row would destroy the only local record of a meeting the user may still need to reason about ("what was that thing that got called off?"), and the message is a real mail row anyway, so a delete would fight the store's server-as-truth rule. The event stays listed with a banner and a badge; nothing on disk moves.

(2) **`>=`, not `>`, for the CANCEL sequence.** RFC 5546 says a CANCEL bumps `SEQUENCE`, but Outlook regularly emits a CANCEL at the same sequence as the REQUEST it kills. A strict `>` silently ignores those. The mirror-image trap is the *stale* CANCEL: a cancellation below the surviving REQUEST's sequence cancelled a version that was already replaced (organizer cancels, then reschedules), and applying it would strike through a live meeting.

(3) **Supersession must be strict.** `latest > (seq, dtstamp)` with a *strict* compare is what makes a re-delivered copy of the current version (same sequence, same DTSTAMP, second mailbox) not mark itself superseded. An `>=` there flags every event whose copies collapsed during dedup.

(4) **`RECURRENCE-ID` scopes everything.** A CANCEL carrying one addresses a single occurrence; folding it under the bare UID tombstones the whole series, which is the single most destructive-looking bug on this surface. Normalise it through the *same* function as `DTSTART` (`DatePerhapsTime::from_property` + `format_date_perhaps_time`), so `RECURRENCE-ID:20260720T120000Z` and `RECURRENCE-ID;TZID=Europe/Berlin:20260720T140000` are one identity; inventing a second timezone path here would have made the two forms two different occurrences.

(5) **Derive, never persist.** The cancellation/version fold is computed from the account's ics blobs on every read, like the REPLY fold before it (#0030). That is what makes arrival order irrelevant -- a CANCEL ingested before its REQUEST is just another row when the fold runs -- and it means there is no stored flag to go stale when the store is rebuilt. The consequence worth stating: RSVP guards must read the *folded* event, not the parsed payload under the cursor, or `V` will happily reply to a cancelled version.

## iMIP REPLY: echo UID/SEQUENCE from the sidecar, not the frontmatter (2026-07-12)

When building an attendee RSVP (`METHOD:REPLY`, ticket #0029), the `UID` and `SEQUENCE` must be copied verbatim from the received invite's sidecar `invite.ics`, never from the `event:` frontmatter cache — the frontmatter is a lossy render/query mirror and can drift, but the organizer's client threads the reply by exact `UID`+`SEQUENCE`. `reply_context_from_ics` (`src/invite.rs`) re-parses the raw `.ics` for this reason. Two more non-obvious REPLY details bit-for-bit matter: (1) a REPLY `ATTENDEE` carries **no** `RSVP` parameter (that lives only on the REQUEST), and (2) `RECURRENCE-ID` is intentionally absent because v1 answers the whole series only (D6) — adding it would scope the reply to a single occurrence. The `icalendar` crate reorders VEVENT properties alphabetically on serialization, so assert on unfolded substring presence, not line order. Local state (`event.rsvp`) is flipped only *after* a successful send, and only via the in-place YAML rewrite (`set_event_rsvp`) that touches the single `rsvp:` line under `event:` and leaves the sidecar and body byte-for-byte intact.

## Organizer-side REPLY reconciliation: surgical nested-sequence rewrite, and idempotency as a byte invariant (2026-07-12)

Reconciling attendee RSVPs into a sent invite (`set_event_attendee_status`, `src/draft.rs`; `src/reconcile.rs`, ticket #0030) rewrites a `status:` line *inside* the `attendees:` block sequence under `event:` — one level deeper than `set_event_rsvp`'s direct child. The nested walk has three traps a naive line-replacer falls into: (1) YAML allows a block-sequence item (`- address:`) to sit at the **same** indentation as its parent key (`attendees:`), so "stop when indent ≤ parent" ends the sequence before it starts — the loop must treat `- ` item lines specially and only terminate on a *non-item* line at/shallower than `attendees:`; (2) when `status:` is the item's inline first key (`- status: ...`), preserving the literal prefix `  - ` (not `"    "` spaces) is what keeps the dash — reconstruct the replacement from `line[..key_col]`, never from `" ".repeat(col)`; (3) a `description:`/`notes:` block scalar can contain lines that look exactly like `- address:`/`status:` mapping entries — the rewriter must never touch them, which falls out for free from only scanning inside the real `attendees:` sub-block. Chose a line-surgical rewrite over a serde re-serialize of just the `event:` block because serde_yaml reflows quoting/indent/key-order and would not round-trip block scalars or CRLF byte-for-byte. **Idempotency is a byte invariant, not a logical one**: `set_event_attendee_status` returns `Unchanged` and skips the write when the target status already matches, so a second `reconcile_account` produces an identical file — the integration test asserts `fs::read` equality across two runs, which is the real contract for "two machines rebuild identical derived state from IMAP alone." Latest-reply-wins is keyed on `(SEQUENCE, DTSTAMP)` (a tuple compare, DTSTAMP as an RFC3339-UTC string that sorts chronologically); replies whose sequence is older than the invite's are dropped. `parse_ics` gained `dtstamp` (via `icalendar::Component::get_timestamp`) purely for this tiebreak. One gotcha unrelated to the feature: test fixtures with unquoted `subject: Re: Plan` fail to deserialize (`mapping values are not allowed`) because the second colon starts a nested mapping — quote any header value containing `: `.

## iMIP REPLY must carry DTSTART for Exchange, and cloning the parsed Property preserves the datetime form (2026-07-12)

RFC 5546 lists `DTSTART` as OPTIONAL in a `METHOD:REPLY`, but Exchange/Outlook reject a reply that omits it: the RSVP arrives as an unusable `not supported calendar message.ics` with "Invalid ICAL element: DTSTART" (live smoke-test failure on ticket #0029, shipped in e058e46). Outlook itself echoes the invite's `DTSTART`/`DTEND` back in its own replies, so `build_reply_ics` (`src/invite.rs`) now does the same. The form-preservation trick: rather than re-parse the invite datetime into a `chrono` value and re-emit it (which would flatten a `TZID`/wall-clock invite to UTC `Z` and drop `VALUE=DATE`), read the already-parsed `icalendar::Property` straight out of the source event's `properties()` map (`event.properties().get("DTSTART").cloned()`) and `append_property` it verbatim into the reply. `Property` is `Clone` and carries both the value and its parameters (`TZID`, `VALUE=DATE`, ...), so a UTC-`Z`, a `TZID=Europe/Berlin` wall-clock, and an all-day `VALUE=DATE` invite all round-trip byte-identically with zero datetime math on our side. Carry `DTEND` when present, else `DURATION` (mutually exclusive in a well-formed invite). Defensive: if the invite genuinely has no `DTSTART`, build the reply without it and `log::warn!` rather than failing — a start-less REPLY is still better than no RSVP. The crate serializes VEVENT properties alphabetically, so assert on unfolded substring presence, not order. Everything else about the reply (single ATTENDEE + PARTSTAT, fresh DTSTAMP, verbatim UID/SEQUENCE, echoed ORGANIZER/SUMMARY) is unchanged; the PRODID is mailypoppins' own (`-//mailypoppins//mailypoppins//EN`) and the reply carries no `CALSCALE`, as Outlook's own reply does (PERSO-200, "Exchange ignores an iMIP REPLY whose TZID has no VTIMEZONE" below).

## Off-Mail pane keys must beat swallowed Global keys, not lose to them (2026-07-20)

The multi-view dispatcher (#0033) swallows mail-specific Global keys when the active view is not Mail (`is_view_agnostic()` gate in `dispatch_normal_mode`, `src/tui/app/keys.rs`) so e.g. `1-9`/`/` do nothing in Contacts/Calendar. But Global resolves *before* the pane context, so a naive "resolve Global → if not view-agnostic, swallow and return" silently steals any key a non-Mail pane wants to rebind — the Contacts fuzzy-search `/` never fired because Global's `/` (FilterMetadata) was swallowed first. Fix: before swallowing a non-view-agnostic Global hit off-Mail, check whether the active view's pane context *rebinds* that same key (`resolve(pane_ctx, ...)`); if it does, fall through to the pane binding instead of returning. Only truly unclaimed mail Global keys are swallowed. The hint bar mirrors this: off-Mail, `render_hint_bar` filters the Global row to `action.is_view_agnostic()` so it never advertises swallowed keys (`1-9 Jump to mailbox`, `/ Filter by metadata`) that the pane may re-own. Regression seam: `contacts_fuzzy_search_filters_list` presses `/` in Contacts and asserts the search input arms — it fails against the swallow-first ordering.

## Compose-wizard/search inputs are append-only; horizontal scroll must keep the tail visible, width-aware (2026-07-29)

The TUI's single-line inputs (compose To/Cc/Bcc/Subject, list `/` search, server search, Contacts fuzzy search, dir/mailbox pickers) have **no cursor column** — the handlers only `push`/`pop`, so the caret is always at the end of the string (`src/tui/app/keys.rs`). They also rendered the whole value from the left with no scrolling, so once a field grew past its width the caret and new text walked off the right edge and became invisible while still working (TKT-0046: "I can't see the email address I am adding past one or two"). Because the model is append-only, keeping the *end* visible is sufficient — no mid-text cursor math needed. The shared fix is `visible_window(text, cursor_char, width)` + `scrolled_input_value` in `src/tui/ui/util.rs`: it walks a per-char display-width prefix table and picks the largest tail that fits `width` cells, returning the slice + `clipped_left`/`clipped_right`/`cursor_col`. Two traps: (1) width must be measured with `unicode-width` (`UnicodeWidthChar::width`, control chars → 0), never `chars().count()` — CJK/wide chars are 2 cells, so a char-count budget overshoots and re-introduces the very overflow you're fixing (the repo's older `truncate()` still counts chars, noted in `docs/herdr-tui-inspiration.md`); (2) slice by collecting `chars[start..end]`, never byte ranges, or a multi-byte umlaut boundary panics. Each caller subtracts its own prompt width and reserves one cell for the block-cursor glyph before calling the helper, and prepends `…` when `clipped_left`. `unicode-width` was already a transitive dep; promoted to a direct dependency. Unit tests in `util.rs` cover ASCII fit/scroll, mid-text cursor, umlaut and CJK no-panic + width-bounded window, empty, and zero-width.

## `account_dir(name)` with an empty name is the shared accounts root, not an empty path (2026-07-29)

`config::account_dir("")` returns `<data_dir>/accounts/` — the parent of *every* account. Any feature that walks an account root from `App::account_config.name` (the Calendar agenda loader, #0034) must therefore guard on a non-empty name, or it silently walks the whole mailstore: every account's events land in one agenda, and unit tests built on `App::default_for_tests` (which leaves `account_config` at `Default`, i.e. `name: ""`) stop being hermetic and start reading the developer's real `~/.local/share/mailypoppins`. The symptom is a test that passes on CI and fails locally (or vice versa) with timing/count noise rather than an obvious path error. Guard at the single point where the root is derived (`App::calendar_account_root`), not at each call site.

## ratatui's `Wrap { trim: true }` is a word wrapper, so a cell-count `div_ceil` under-reserves rows (2026-07-29)

Reserving `display_width(text).div_ceil(width)` rows for a wrapped `Paragraph` is the *character-packing* lower bound, not the height ratatui actually needs: `WordWrapper` breaks on whitespace, so every word that straddles a boundary costs an extra row. The Calendar pane's Outlook caveat (#0034) was clipped at 16 of the 231 terminal widths sampled, and the truncation ate the operative clause (`Graph sync (#0036)` gone at 164 columns, everything after `need` gone at 113). The fix is a small greedy word-wrap counter mirroring `WordWrapper` (`wrapped_rows` in `src/tui/ui/calendar.rs`): pack words separated by one space, and break a word wider than the pane across rows. Two test traps this hid behind: (1) a unit test asserting the reserve formula against itself (`caveat_rows(30, 20) == cells.div_ceil(30)`) is tautological and locks the bug in — assert against *rendered* rows via `TestBackend` instead; (2) when flattening a `TestBackend` buffer to search for text, iterate the block's **inner** area, not the whole frame, or the box-drawing border glyphs splice into the string and every `contains` fails for the wrong reason.

## `.md` files under an account root are not all our mail: attachment dirs are sender-controlled (2026-07-29)

`parse.rs` writes inbound attachments to `<mailbox>/<stem>_attachments/<name>.md` and mirrors them to `<account>/attachments/<message-id>/<name>.md`, and `sanitize_attachment_filename` preserves the `.md` extension. Any unbounded `WalkDir` over the account root that trusts `*.md` frontmatter is therefore parsing attacker-chosen content: an attached `.md` with an `event:` block and a real invite's UID plus `sequence: 4294967295` displaces the genuine agenda row (attacker summary, organizer and start time), and the same trick with `method: CANCEL` strikes a real meeting through. The live mailstore already holds 72 attachment `.md` files. The Calendar loader of the day skipped any path with a component equal to `attachments` or ending in `_attachments` (`is_attachment_path`); #0038 retired the walk altogether, and the loader (`src/agenda.rs` since #0126) reads `messages` rows and `invite.ics` blobs, so the exposure is gone by construction. `reconcile::build_index` has the same unbounded walk and is tracked as TKT-0047. Every other body-reading walk in the repo is already `max_depth(1)`.

## IMAP `HEADER` is a substring match, so a Message-ID lookup needs a client-side exactness pass (2026-07-29)

RFC 3501 defines `HEADER <field> <string>` as "contains the specified string in the text of the header", not equality, so `HEADER "Message-ID" "abc@x"` also returns `<prefix-abc@x>` and `<abc@x.evil.net>`.
Two things make the `message-id:` search prefix (TECHLEV-6) exact.
First, the query always goes out angle-bracketed (`bracketed_message_id`), because the brackets are what pin both ends of the identifier inside the header text.
Second, `retain_exact_message_id` re-checks equality on the parsed results; the Graph backend runs the same pass (`retain_exact_message_id_graph`) over its `internetMessageId eq` filter.
The filter lives in `fetch_emails_on_session`, the single seam every IMAP search path goes through (CLI, TUI `f` overlay), rather than at the call sites.
Comparison is `eq_ignore_ascii_case` on the bracket-stripped value: servers are inconsistent about the domain part's casing, and this is still equality, never a substring.

## The TUI cursor is a bare index, so any list rebuild silently moves it (2026-07-30)

`App::list_index` indexes `visible`, which indexes `emails`, and none of those three levels carries the identity of the row the user is looking at.
Every reload therefore had to "preserve" the selection with `list_index.min(visible.len() - 1)`, a clamp that only guarantees the index is in range, not that it still points at the same email.
Two everyday operations break it: approving a draft rewrites `status:`/sort key so the list re-sorts, and new inbox mail prepends a row so everything shifts down one under queued keystrokes.
The fix is to anchor on `EmailEntry::path`, the de-facto stable key the codebase already keys `selection` and `set_email_read` on: `cursor_anchor()` before the rebuild, `restore_cursor(anchor, fallback)` after, with the old clamp as the fallback when the anchored email is genuinely gone.
`BgResult::MailboxLoaded` (`src/tui/bg.rs`) is the single funnel every async reload passes through, so anchoring there covers `reload_current_mailbox`, watcher-triggered fetches and sync arrivals at once.
Two site-specific traps: in `switch_account` the anchor captured before the swap belongs to the *outgoing* account and can never match, so the incoming account's path is parked in `AccountState::cursor_path` by `save_to_account` instead; and in the batch-removal path the fallback must be the number of *surviving* rows above the old cursor, or archiving rows above the cursor drags it downward.
Intentional resets (`apply_search_filter`, `reload_from_cache`, a real mailbox change) still go to row 0 by design.

## Status transitions must be line surgery, not a frontmatter round-trip (2026-07-30)

`mark_as_approved` / `mark_as_draft` / `update_status_to_sent` used to `parse_email_draft` into `EmailFrontmatter`, flip one field, and `serde_yaml::to_string` the struct back.
`EmailFrontmatter` has no `date` field, so every approve silently deleted the `date:` line (plus any user-added key) and added `cc: null`/`bcc: null` noise.
The TUI's `resolve_date` then fell back to `sent_at` (null) and finally to the filename, which for a TUI-created `draft-%Y%m%d-%H%M%S.md` does not parse, so `date_sort` became empty and the approved row teleported to the bottom of the list.
Any writer that re-serializes a partial view of a document is lossy by construction; the repo already had the right pattern in `rewrite_draft_recipients` and `set_event_rsvp`.
`rewrite_frontmatter_scalars` (`src/draft.rs`) now backs all three, replacing only the named top-level key lines and appending absent ones before the closing fence.
`update_status_to_sent` keeps a serde fallback for exactly one caller: `mp invite` builds a synthetic `EmailDraft` that was never written to disk, so there are no source bytes to preserve.
The regression seam is a byte-equality assertion (`after == before.replace("status: draft", "status: approved")`), which catches field loss and reflowed quoting that a struct-level assertion cannot see.

## An atomic rename replaces the inode, so it silently resets the target's permissions (2026-07-31)

`write_atomic` (`src/draft.rs`) creates a temp sibling and renames it over the destination, which is what makes the overwrite atomic, but the renamed file carries its *own* inode and therefore its own mode: a draft the user had chmod'ed to 0600 came back 0644 (umask default) after every approve, demote or mark-as-sent.
The fix copies the existing target's mode onto the temp file *before* the payload is written, not after, so the content is never briefly on disk under wider permissions than the user asked for.
A target that does not exist is left alone, so a newly created draft still follows the umask rather than inheriting some arbitrary earlier mode.
The same trap applies to any copy-and-rename writer; `secrets::write_secret_file_atomic` dodges it only because it hardcodes 0600 on the temp file.

## `mailparse` decodes 8-bit header bytes two different ways (2026-08-05)

Bytes 0x80..0x9F reach the user as different characters depending on where they sit in the message.
Inside an `=?ISO-8859-1?Q?...?=` encoded-word, and inside a body declared `charset=iso-8859-1`, they decode as windows-1252, so 0x93/0x94 become the curly quotes the sender meant; that mapping is what the WHATWG encoding standard and every browser do with the `ISO-8859-1` label.
Raw in a header with no encoded-word at all, they decode as strict ISO-8859-1 instead, so the same bytes land as the invisible C1 control characters U+0093/U+0094 and get written straight into the frontmatter.
Charset decoding is otherwise solid on the receive path: ISO-8859-1, windows-1252 and Shift_JIS bodies, quoted-printable included, all come out right, and a latin-1 HTML body is transcoded to UTF-8 with its stale `<meta charset>` replaced.
The oracles are in [tests/mime_oracle_integration.rs](../tests/mime_oracle_integration.rs), tagged `parity` or `known-bug` per #0049.

## clap's `--help` is not always the long help (2026-08-05)

Snapshotting the CLI surface in-process with `Cli::command().render_long_help()` records a layout no user ever sees.
clap only wires `--help` to the long help when the command actually has long help somewhere; `mp draft send --help` and `mp draft send -h` are byte-identical compact output, while `mp util dump-keys --help` differs from `-h` because that one carries a multi-paragraph doc comment.
The in-process route also needs `.bin_name("mp")` (clap otherwise prints the `#[command(name)]`, "mailypoppins") and a `cmd.build()` to propagate that name into nested usage lines.
Running the built binary through `env!("CARGO_BIN_EXE_mp")` avoids all three traps, needs no dependency, and costs about 0.25s for the whole 38-screen walk.

## `attachments:` holds source paths on the send side (2026-08-05)

The frontmatter key means two different things depending on which way the mail went.
On received mail it lists the file names saved into the sibling `<stem>_attachments/` directory, but on drafts and sent mail it holds whatever the sender typed, which is the *source path* of the file to attach: the real tree has entries like `/tmp/audio-scripts/sql-kg-rag/01-segment1-introduction.mp3` and one under `/home/sylvain`.
Anything that treats the list as a set of names therefore leaks absolute paths, and any size lookup that joins the entry onto a directory silently resolves against the filesystem root instead (`Path::join` with an absolute argument discards the base).
`mp util dump-mailbox` reduces each entry to its file name before both the output and the size lookup ([src/dump.rs](../src/dump.rs)); the same normalisation is what the SQLite store will need to reproduce the dump.

## FTS5 external content silently accepts a column the content table lacks (2026-08-06)

The store's schema sketch declares `messages_fts USING fts5(subject, from_, body_text, content='messages')`, but `messages` has no `body_text` column because the body lives in a blob.
`CREATE VIRTUAL TABLE` accepts that without complaint, and so do explicit `INSERT`s into the index and `MATCH` queries that only return `rowid`: FTS5 resolves content columns lazily, at the moment a query actually needs a column *value*.
The failure surfaces later as `no such column: T.body_text` from `snippet()`, `highlight()`, `SELECT subject FROM messages_fts` and the `INSERT INTO messages_fts(messages_fts) VALUES('rebuild')` command.
So the search path must join the matched rowid back to `messages` for anything it wants to display, and the index has to be written by ingest rather than rebuilt from the content table.
That is workable here only because a store that loses its index is dropped and refilled by the next sync ([src/store/schema.rs](../src/store/schema.rs)).

## A blob refcount that unlinks inside a transaction can outlive its rollback (2026-08-06)

`BlobStore::release` ([src/store/blobs.rs](../src/store/blobs.rs)) is handed the caller's connection so the decrement commits with the row that dropped the reference, but the `unlink` at refcount zero is a filesystem call and does not roll back with it.
A caller that releases and then rolls back therefore keeps a row whose `body_blob` names a file that is already gone.
That direction is survivable because the server is truth (a missing blob reads as evicted and is re-fetched), while the opposite direction is not: a committed row pointing at bytes that were never written is a hole in the read path.
Same reasoning drives the write order on the ingest side, where the blob file is written *before* the transaction that acquires the reference, so a crash leaves an unreferenced orphan rather than a dangling hash.
The temp file also lives in the destination fan-out directory (`blobs/ab/cd/.<hash>.tmp.<pid>.<n>`), not in a shared temp root, so the rename stays on one filesystem and an interrupted write is invisible to both `contains` and `read`.

## FTS5 external-content: delete before you release the blob you deleted from

`messages_fts` is external-content over a `messages` table that has no
`body_text` column, so `'rebuild'` and a plain `DELETE FROM messages_fts` both
fail and the only way to remove an entry is the FTS `'delete'` command with the
*original* column values.
On re-ingest those values include the old body text, which lives in the old body
blob, and `BlobStore::release` unlinks that blob the instant its refcount hits
zero.
Releasing the old references before issuing the `'delete'` therefore makes the
old body unreadable and leaves a stale FTS entry behind that no later write can
remove (#0037 unit 4a).
Order is: write the row, delete the old FTS entry, re-point the blob references,
insert the new FTS entry.

## The outbox holds a plain blob reference, and a failed row keeps its bytes

An `outbox` row's `raw_blob` is acquired through `BlobStore::acquire` with **no** `message_blobs` row, because that table's foreign key targets `messages` and a submission is not a message (#0037 unit 4b).
The reference is released when the row reaches `done`, inside the same transaction, and on an explicit `outbox::discard`.
It is deliberately *not* released on the transition into `failed`: that state exists so a human can read the message SMTP may or may not have delivered, and releasing would unlink exactly those bytes.
Completion also ingests the sent copy *before* releasing, so the raw hash passes from the outbox reference to the message's own reference without touching zero (`release` unlinks the instant it does).

## async-imap 0.11 discards APPENDUID

`Session::append` returns `Result<()>` and its tagged-`OK` response code, where `APPENDUID` lives, is dropped inside the crate's private `check_done_ok`; the stream is private too, so the command cannot be re-run by hand from outside.
What survives is still a definitive acknowledgement, because `async-imap` turns any non-`OK` tagged response into an error, so a successful return means the server filed the message.
`ImapSentMailbox::append` ([src/imap_client/sent.rs](../src/imap_client/sent.rs)) therefore recovers the UID with the same `UID SEARCH HEADER MESSAGE-ID` the dedup path runs and stores it on the row.
Reading the real `APPENDUID` needs a patched or vendored `async-imap`; the `SentMailbox` seam is where that would land.

## lettre drops the Bcc header, so the envelope has to be stored separately

`Message::builder().bcc(...)` puts the address in the envelope and then removes the `Bcc` header from the built message, unless `keep_bcc()` is called (lettre 0.11, `message/mod.rs`).
That is correct for a blind copy and fatal for anything that tries to reconstruct a submission from the message bytes: the blind recipients are simply not in there.
The durable outbox therefore stores an `envelope` column (`from:` plus one `to:`/`cc:`/`bcc:` line per recipient) alongside the raw blob, and a resumed send addresses from that, never from the headers (#0037 review).

## A schema amended in place needs a column check, not just a table check

The store has no migrator: a version mismatch or a missing table drops and rebuilds the file.
A column added to an existing version is invisible to both checks, so a store written by an earlier build of the same version passes validation and then fails every write against the new column.
`schema::REQUIRED_COLUMNS` exists for exactly that window and is checked beside `REQUIRED_TABLES` on open; it is emptied again whenever a change bumps `SCHEMA_VERSION` (#0037 review).

## An external-content FTS5 index cannot be corrected without the old row values

`messages_fts` was declared `content='messages'` over a `messages` table that has no `body_text` column, so the index was written by hand and the only way to undo an entry was the `'delete'` command replaying the *old* subject, from and body.
Re-ingest read the old body back from its blob, and a blob the retention sweep had already evicted left it with nothing honest to say: it skipped the delete and the row stayed indexed twice (#0037 known issue).
`content=''` with `contentless_delete=1` (FTS5, SQLite 3.43+; the bundled build is 3.46) makes `DELETE FROM messages_fts WHERE rowid = ?` legal with no column values at all, which removes the dependency instead of working around it.
Nothing else changes: a contentless index was already the only thing the code could use, since `snippet()`, `highlight()` and column reads never worked on the external-content declaration either (#0038 unit B).

## The blob store is content-addressed, so two identical bodies are one file

A test that evicts "one message's body" by unlinking its blob evicts every message that happens to carry the same bytes, because the hash is the filename and the refcount is per hash.
Fixtures that need one readable and one evicted body must give the two messages different text (#0038 unit B).

## Our own RSVP needs no stored column, because the sent copy lands during the send

`outbox::ingest_sent_copy` runs inline from `send_durably` -> `settle()`, so the `METHOD:REPLY` we just emailed is already a row in the store's `sent` mailbox by the time the send returns.
Our own `PARTSTAT` is therefore derivable immediately from the same blobs every other attendee's status comes from, with no sync lag, no extra column and no write against the invitation.
That is what makes derive-on-read viable for the whole fold: [src/reconcile.rs](../src/reconcile.rs) writes nothing, and `own_rsvp` falls back to whatever `PARTSTAT` the organizer's own REQUEST carries for us, which is the same fact from the other direction once they have processed the reply (#0038 unit C).

## The invite badge is a listing-query column; the event card is a lazy parse

Two things need to know about an iMIP payload and they have opposite shapes.
The list badge needs an answer for every row of the mailbox, so it rides on the listing query as an `EXISTS (SELECT 1 FROM message_blobs ...)` column (`MessageRow.is_invite`) and costs no blob read at all.
The preview event card needs a fully parsed event for exactly one row, so it is read and parsed on demand and memoised beside the body in `PreviewInvite`, keyed by `(account, MessageRef, generation)` like `PreviewBody`.
Parsing every row's ics to fill an `Option<EventFrontmatter>` on the entry, which is what the pre-store build effectively did through frontmatter, would put back the per-row blob read the lazy body work had just removed (#0038 units B and C).

## A self-invited event ties on `(sequence, dtstamp)`, so the sent copy must win explicitly

One event usually exists as several rows: the copy in `sent`, the copy the server dropped in `inbox`, and any archived copy.
They are deduped by iCal UID keeping the highest `(sequence, dtstamp)`, but a self-invited event shares one `DTSTAMP` across every copy, so that comparison ties and the winner falls to the next component.
With a plain identity tiebreak the winner is whichever mailbox name sorts last, and `is_organizer` flips off for any custom mailbox sorting after `sent` (`team` beat `sent`).
The rank is therefore `(sequence, dtstamp, is_organizer, mailbox, uid)`, with the organizer flag load-bearing above the identity, in [src/agenda.rs](../src/agenda.rs) (#0034, carried onto rows in #0038, moved out of `src/tui/` in #0126).

## A deleted row's id is handed to the next message, so no reference may cross a delete

`messages.id` is a plain `INTEGER PRIMARY KEY`, which is `rowid`, and SQLite assigns `max(rowid) + 1`.
Delete the row and the number goes back in the pool: the next ingest into an empty table is handed the id the deleted message had, so a `MessageRef` kept across the boundary does not merely miss, it silently names a different message.
Every holder therefore drops it at the mutation: the list, the selection set and the cursor anchor are scrubbed in `App::remove_selected_from_list` and its batch twin, and the hazard itself is pinned by `a_deleted_row_id_can_be_handed_to_the_next_message` in [src/store/write.rs](../src/store/write.rs) (#0038 unit D).

## A moved row cannot keep its uid, because `UNIQUE (account, mailbox, uid)` is the identity

Moving a message locally is an `UPDATE messages SET mailbox = ?`, and the destination may already hold a row under the source's UID: uids are per-mailbox counters, so a collision is ordinary rather than exotic.
The moved row parks on `uid = -id` instead, a value no backend produces (IMAP uids are unsigned and `ingest::graph_uid` clears the sign bit) and unique by construction, which reads as "moved locally, not yet seen there by a sync".
The next sync of the destination finds the row through the `message_id` index and writes the real uid over it, which is the same rebind a UIDVALIDITY reset takes, so nothing extra is needed to converge (#0038 unit D).

## A command that walks a tree the build no longer writes reports success, not absence

`mp open` and `mp save` called `list_attachments` on the `<stem>_attachments/` directory ingest stopped writing, got an empty list, printed "No attachments found" and exited 0, for messages that do have attachments.
An empty walk is indistinguishable from an empty result, so the moment a data source is decommissioned, every reader of it has to decline explicitly rather than be left to discover nothing there.
The rule applied in #0038: path-taking commands fail with the `#0050` boundary line before any filesystem access, which is also what stops `mp reply` and `mp forward` from surfacing a bare I/O error from `parse_email_draft` as if the user had named a bad file.

## A required frontmatter field that our own template leaves blank makes the file invisible

`mp new` wrote the draft skeleton with a bare `subject:` key, which YAML reads as null, and `EmailFrontmatter.subject` was a mandatory `String`.
The draft therefore failed to parse, the drafts index skipped it with a log line nobody reads, and `mp new` printed a selector that `mp path`, `mp edit` and `mp list` could not resolve: the command reported success and produced something unreachable.
The fix has to be both halves, and the halves are not interchangeable.
A file this build writes must parse in this build, so the skeleton writes `subject: ""` rather than leaning on parser leniency; and the field tolerates null and absence, because agents write drafts into `drafts/` by hand and a strict field turns their file into a silent skip instead of a visible error.
`validate_draft` still refuses an empty subject, which is where an unsendable draft should be reported: an index that drops rows is a diagnosis nobody can reach, a validator that says "Missing 'subject' field" is one they can (#0050, [src/types.rs](../src/types.rs) and [src/draft.rs](../src/draft.rs)).

## The Message-ID a header carries is not the key a selector uses

Ingest stores the `Message-ID` header verbatim, angle brackets included, because that is what the wire format says.
The `mp://` selector key is defined as the identifier without them, so `resolve_received` looking the key up as stored matched nothing at all, and `Selector::for_message` would otherwise have printed every selector with a trailing `%3E`.
Delimiters are not part of an identifier: `Selector::for_message` strips them, and every store lookup of a Message-ID asks for both forms at once through `find_by_message_id`, so a pasted mail header and a hand-typed key both land on the same row ([src/store/read.rs](../src/store/read.rs), #0050, PERSO-248).

## A guess about what a string is must not run on a string that already said

`selector::parse` refused anything ending in `.md` as a filesystem path, so that `mp archive ./inbox/mail.md` names the real mistake instead of "no match".
The heuristic ran on the whole input, scheme included, which made the canonical form of any key ending in `.md` unparseable: a Message-ID on a `.md` ccTLD, or a draft id ending that way, could be printed by the build and then refused by it.
A heuristic is for ambiguous input only.
Once a string carries its scheme it has declared what it is, and the parser has no business sniffing it ([src/selector.rs](../src/selector.rs), #0050 review).

## A derived index keyed on a field the user controls needs a collision report, not just a winner

The `drafts` table is keyed by `(account, id)` and the reindex upserted, so two files carrying the same `id:` frontmatter collapsed to one row: the losing file stayed on disk and stopped being addressable by any selector, with nothing said anywhere.
The fix is visibility rather than resolution, because nothing but the user can say which file was meant: the reindex picks a deterministic winner (newest file, ties broken by path, so a re-index never flips the answer) and reports the pair, in the log and on `mp`'s stderr, naming both paths ([src/store/drafts.rs](../src/store/drafts.rs), #0050 review).

## A typed key that only one half of the list can produce silently kills the other half's batch

The TUI's multi-select set was keyed on `MessageRef`, the id of a `messages` row, which drafts do not have: `entry_from_draft` leaves `msg` empty and carries the indexed `id:` instead.
`Ctrl+a` therefore selected nothing in the Drafts mailbox, `v` toggled nothing there, and `A` / `D` always fell through to their single-draft path, so `Action::BatchApprove` and `Action::BatchMarkDraft` were reachable by keystroke, present in the keymap and in the help overlay, and unreachable in fact.
Nothing failed: the confirmation dialog never opened, and a flow that does not run reports nothing.
The fix is to make the two namespaces a type the set can hold, `EntryKey::Msg(MessageRef) | EntryKey::Draft(String)`, and to have each batch filter the set to its own half rather than assume homogeneity ([src/tui/app/types.rs](../src/tui/app/types.rs), #0052).
When a list holds two kinds of row, any set keyed on one of them is a dead end for the other, and the compiler cannot see it because `filter_map` on the absent field is perfectly well typed.

## The rule a command enforces is not always in the function named after checking

`mp draft send` calls `validate_draft`, which checks recipients, subject and address syntax, and says nothing about approval.
The approved-status requirement lives in `send::build_draft_message`, which refuses anything whose `status:` is not `approved` before the outbox row is written.
Porting the TUI's send by mirroring the validator alone would therefore have shipped a `s` key that sends unapproved drafts, which is the one thing the draft/approved split exists to prevent.
Mirroring a CLI path means calling the same functions in the same order, not reproducing the checks that look like checks ([src/send.rs](../src/send.rs), #0052).

## An editor window over a copy nothing reads back is a false affordance

The file build's TUI opened a received message, and a server-search hit, in `$EDITOR` by handing it the `.md` the ingest had written.
After #0037 there is no such file, and the tempting port is to materialise the message into a temp file and open that: the window looks the same, the keystroke works again, and no status line says "cannot".
It is worse than a decline, because the user's edits are accepted, saved, and dropped on the floor, which is the same family as a send that reports success on a failed submission.
The rule the branch settled on: port a flow only where the artifact behind it is real, decline permanently and say why where it is not, and let a materialised copy carry a flow only when the flow is inspection rather than composition (the calendar's Open event source hands `$EDITOR` a copy of the invite's `.ics`, which is worth reading and was never meant to be written back) ([src/tui/actions.rs](../src/tui/actions.rs), #0052).

## Overriding `$TMPDIR` per test wipes the temp dirs of every parallel test

The store-backed file tests wrote into `/tmp/mailypoppins-<row id>`, which is the exact path a real `mp open` of that row uses, so a test run and a live session collided on the same directory.
The obvious isolation, pointing `$TMPDIR` at the fixture's own tempdir and removing it on drop, is worse: `$TMPDIR` is process-wide, so every `tempfile::tempdir()` on another test thread lands inside the fixture's tree and disappears mid-test when the fixture drops.
The isolation has to outlive any single test: one directory per process, created once and never removed while the process runs, with the per-fixture part only setting and restoring the variable ([src/tui/actions.rs](../src/tui/actions.rs), #0052 review).

## A per-open integrity check turns every read into a walk of the whole file

`Store::open` ran `PRAGMA integrity_check` on every open, which is a full walk of every page: 240 ms on a 44 MB store.
The TUI opens a store per call rather than parking one, because `rusqlite::Connection` is not `Sync`, so the check ran once per `j`/`k` (the preview-body memo misses on every cursor move) and ten times before the first paint.
The startup and keypress latency the owner reported was one line of validation multiplied by an access pattern nothing had measured against it.
Deleting the check was not available either: the store has no migrator, and drop-and-rebuild-on-corruption is what stands in for one.
The shape that keeps both is amortisation, a process-wide registry keyed by canonical store path, so the first open of each file still validates in full and still triggers the rebuild while later opens skip it ([src/store/mod.rs](../src/store/mod.rs)).
The general form: a validation whose cost is proportional to the whole artifact must be tied to the artifact's lifetime, never to the handle's.

## A comment explaining why nothing needs invalidating is a landmine once the read path moves

`BgResult::Fetch` and `BgResult::Sync` set a status line and stopped, under a comment reading "Ingest writes no `.md`, so a sync never changes what the list is reading and there is nothing to invalidate".
That was true for exactly one ticket, the #0037 interim state where ingest wrote to the store and the list still read files.
#0038 moved the list onto the store and nobody went back for the comment, so refresh stopped refreshing: new mail, applied read flags and rows the server had dropped were all invisible until a mailbox switch or a restart.
The comment is what made it survive review, because it reads as a considered decision rather than as a gap.
A comment that justifies an absence should name the condition it depends on, so that grepping for the condition finds the comment when the condition changes ([src/tui/bg.rs](../src/tui/bg.rs), #0038 follow-up).

## A delete and the insert that justifies it must not be split across iterations of a loop

The prune deleted the rows a mailbox's fetch proved gone, and its safety argument was that a message archived in another client is re-ingested at its destination by the same sync.
That argument holds for the sync, not for one iteration of it: targets are walked in order (inbox, archive, sent), so a prune applied inside the loop deleted the inbox row a full mailbox fetch before the archive pass inserted the replacement.
In that window the store held no row for the message at all, its body blob dropped to refcount zero and was unlinked from disk, and an archive fetch that failed (the loop logs and continues to the next target) left the message locally lost until a later sync.
The fix is to collect the per-target diffs during the loop and apply every delete in a second pass after it, so the ordering the comment claims is the ordering the code has ([src/imap_client/store_sync.rs](../src/imap_client/store_sync.rs), #0038 follow-up).
When a destructive step is justified by a compensating step elsewhere, the two belong in the same phase, and the test that pins it has to assert the state *between* them (never zero rows, never a released blob) rather than only the endpoints.

## Registering a check before its verdict makes a failure look like a pass

`open_validated` noted the file as integrity-checked and then compared the result, so a store that failed the walk was recorded as checked for the rest of the process.
Only `Store::open`'s own `forget_integrity_check` on the rebuild path hid it, which makes the correctness of a cache entry depend on what the caller does with the error.
A memo of "this was verified" is written on the success branch, never before the branch ([src/store/mod.rs](../src/store/mod.rs)).

## A memo keyed on one row kind blanks the other kind instead of failing

The preview body was memoised under a key built with `self.selected_email()?.msg?`, and a draft row has no `msg`.
The `?` turned "this key cannot name a draft" into `None`, `None` filled the memo with an empty string, and the Body pane rendered blank for every draft with no error, no log line and no failing test.
Nothing in the code said drafts were unsupported; the capability gap was expressed only as a silently absorbed `Option`.
The fix was to widen the key to the enum that already names both kinds of row (`EntryKey::Msg` / `EntryKey::Draft`) so each arm has to be written out and a new kind of row breaks the match instead of the pane ([src/tui/app/mod.rs](../src/tui/app/mod.rs)).
Where a key is derived from a value that has more than one shape, prefer the enum over a chain of `?`: a `None` that means "not applicable" and a `None` that means "nothing selected" must not be the same value.

## Under server-as-truth, a local artifact that has been submitted has to be retired, not annotated

Sending a draft rewrote its `status:` to `sent` in place, which was correct while `sent/` was a directory of `.md` files and the draft was the only local record.
After #0037 the sent copy is the server's, APPENDed by the durable outbox and read back into the store, so the annotated draft became a second and staler copy of a message that had already left, sitting in the Drafts list and in `mp list` with nothing left to do to it.
An in-place status flag is the file build's way of saying "this moved on"; once something else owns the moved-on copy, the flag has to become a deletion.
The exception is the partial send: it keeps the marked file because the file is the only thing that still names the recipients who did not get it ([src/draft.rs](../src/draft.rs), `settle_sent_draft`).

## Deleting the local copy is only safe once the replacement copy exists

`settle_sent_draft` retired a fully sent draft on the argument that the server's copy replaces it: the durable outbox APPENDs the message to Sent and ingest reads it back into the store.
The argument holds only when there is an outbox row, and `send_durably` deliberately sends without one when the store cannot be opened, reporting `state: None` rather than refusing the send.
That branch is rare enough to be invisible in testing and is exactly the one where the deletion is unrecoverable: no APPEND, no ingest, and the recipients hold the only copy of the message.
A retirement now requires the report to be both complete and durable, which is a precondition on the *replacement* rather than on the send ([src/draft.rs](../src/draft.rs), `settle_sent_draft`).
When a fallback is written that trades a guarantee for availability, every later step that assumed the guarantee has to name it in its own condition; the fallback's own comment will not find them.

## A full rebuild is a deletion, so it needs the same precondition as one

`mp contacts rebuild` regenerates a derived index, which reads like a refresh and is not one: it replaces a corpus the send/sync hooks accumulate incrementally, and the only thing it can offer in exchange is what its source currently holds.
When the source was the deleted `.md` tree the exchange was a populated cache for nothing at all, and three call sites persisted it without looking (#0053).
The source being right again does not retire the guard, because the sources are not equivalent: an account whose store carries no rows yet still has months of hook observations, and a rebuild would still trade them for zero.
An empty result from a full rebuild is now read as a failure to read rather than as an empty world, and refused ([src/contacts/cache.rs](../src/contacts/cache.rs), `save_rebuilt_cache`).

## A detection window and a download window that are not the same window never converge

The Graph sync decided what was new by enumerating the whole folder and then downloaded it by asking the folder for its `$top` most recent messages.
For a message that is new to the store but old on the server, one message moved into Archive in Outlook web, the two windows never intersected: it was reported new on every sync and downloaded on none, and the `skipped.min(20)` over-fetch in the code was an admission that the numbers were not expected to line up.
No error surfaced, because both halves were doing exactly what they were written to do.
The fix is to make the download name what detection found rather than approximate it: fetch each detected id by id, twenty per Graph `/$batch` call ([src/graph.rs](../src/graph.rs), `fetch_messages_by_ids`).
When a diff is computed over one set and applied to another, the sync's progress depends on an overlap nothing in the code enforces; make the second set the output of the first.

## Reusing a client across a poll loop means owning its token's expiry

Rebuilding the Graph client on every watcher pass cost a keyring read and a fresh connection pool per minute, but it also hid a dependency: it refreshed the OAuth2 access token as a side effect.
Keeping one client for the life of the watcher removes the cost and the refresh together, and an access token expires after about an hour, so the loop would have started 401-ing mid-session with nothing in the code saying why.
`GraphClient::refresh_token` now updates the token in place and the watcher calls it once per pass, which keeps the pool and re-reads the cached token only ([src/graph.rs](../src/graph.rs), [src/tui/helpers.rs](../src/tui/helpers.rs)).
Before hoisting a construction out of a loop, list what the constructor did besides construct.

## A prune deletes by identity, so a row the server never listed under that identity is always "vanished"

The Graph prune computes `store − server` over `internetMessageId` and deletes the difference, which is correct for every row the server put there.
A Graph send used not to produce one: `sendMail` took JSON with no `Message-ID`, Exchange stamped its own, and the outbox had already filed the local copy under a uid derived from *our* id, so that row was in the difference on every pass from the moment it was written (#0065).
Since PERSO-144 `sendMail` takes MIME, which carries mailypoppins' own `Message-ID`, and Exchange keeps it, so the Sent copy keys on the same uid as the local row (confirmed by the live test of 2026-10-21: one `sent` row per `Message-ID`); since #0063 a larger message goes as a draft created from the same MIME.
The mismatch remains only for a message whose body alone is over 3.5 MB, which still goes as a JSON draft with an Exchange `Message-ID`.
Deleting it releases the raw MIME, which on a Graph account is the only copy that will ever exist.
The IMAP path was immune by accident rather than by design: its prune was clamped to the fetch window's numeric range, and a `graph_uid` hash sits far above any real UID. Since #0072 the clamp is deliberate, `UIDNEXT - 1`, and IMAP runs the same age guard.
Two shapes of row are exposed this way, the locally synthesised one and the one whose server copy has not been filed yet, and both are recent; the guard is therefore an age window on the row rather than an exemption for the `sent` role, which would have made the duplicate permanent ([src/ingest.rs](../src/ingest.rs), `prunable_uids`).
When a diff drives deletions, ask which rows were written by something other than that diff's own source.

## A capped download and an uncapped diff are safe only one target at a time

A quick sync caps the download at `limit` and computes the vanished set over the whole folder, which reads as a conservative pairing: fetch less, delete only what is provably gone.
It is not, because the argument that lets an inbox row go is that *another* target ingested the copy the message moved to, and the target that was capped is the one holding that copy (#0065).
Gating each target's prune on its own coverage would have left exactly the reported case unfixed, since the inbox pass truncates nothing when a hundred messages are moved to Archive at once.
The gate is therefore the whole pass: every target enumerated in full and downloaded in full, or nothing is pruned this run ([src/graph.rs](../src/graph.rs), `pass_may_prune`).
When two halves of an operation have different scopes, the safety condition belongs to whichever half the *other* one depends on.

## A tolerant parse is a prune-safety property when the strict one fails a whole batch

`GraphBatchEntry.headers` was `HashMap<String, String>`, which is the honest type for what an HTTP header is and the wrong one for what a `/$batch` response is: the twenty sub-responses are parsed as one document, so a single header value serialised as a number or an array fails the deserialization of all of them.
That is not one lost message but zero downloads for that folder on every pass, and, since the prune now waits for a pass that downloaded everything it found (#0065), a prune suspended for as long as it lasts.
The value type is `serde_json::Value` and the seconds are extracted where they are read (#0065 follow-up, [src/graph.rs](../src/graph.rs)).
A field the code never reads should not be able to fail the parse of the fields it does; when a parse covers a batch, its strictness is measured in units of the whole batch.

## "Did it fetch everything" is not the same question as "did the limit truncate it"

The Graph prune gate derived its coverage flag from `found > new.len()`, the cap, and stopped there.
Everything else that makes a download short was invisible to it: a failed sub-response, a batch that spent its failure budget, a body that did not parse, an ingest that errored and only warned.
A throttled-out Archive pass therefore returned an empty vector, reported a complete download, and opened the gate on inbox rows whose archive copies had never landed, which is precisely the loss the gate was added to prevent.
The flag is now folded from the counts at each step, ids asked for against messages returned against rows written ([src/graph.rs](../src/graph.rs), `fetch_new_messages`).
A safety flag derived from one cause of a condition asserts the condition; derive it from the effect instead.

## A query error and an empty result are different answers, and `unwrap_or` merges them

`prunable_uids` read each candidate row's date with `.unwrap_or(0)`, and `0` is "very old", so a locked database or a malformed row made the row maximally prunable.
The intended meaning of the default was "no such row, so the delete is a no-op", which is true only for `QueryReturnedNoRows`; every other error arrived at the same place and failed open, on the one code path in the crate whose failure mode is deletion.
The arms are now separate, and a lookup that errors holds the row back (#0065 follow-up, [src/ingest.rs](../src/ingest.rs)).
`unwrap_or` on a query is a decision about every error the query can produce; when the caller deletes things, write the arms out.

## Four copies of one orchestration do not drift evenly; they drift toward the weakest error handling

`mp send`, `mp send-approved` and the two TUI send keys each carried their own copy of build, submit, settle, bump, reindex (#0058).
Diffing them before merging turned up three divergences that no test and no reader had noticed: the TUI's send-approved never refreshed the drafts index, the CLI's Graph send-approved silently dropped an attachment it could not read (`if let Ok(content)` where the other three propagated), and a Graph transport error in that same loop aborted the whole batch where the SMTP loop counted one failure and carried on.
None of the three is a copy-paste slip; each is a place where one copy was edited and the others were not, and the weaker handling is the one that survives because it never fails a test.
Unification is therefore not a mechanical merge: every divergence found is a decision to take deliberately and to write down, because whichever copy you started from silently becomes the contract for all four call sites.
When collapsing duplicated orchestrations, diff them first and treat the differences as the findings, not as noise.

## A capability guard that asks "did the config load?" turns a load failure into a silent fallback

`App::is_graph()` is `graph_config.is_some() && auth_method == Graph`, and both TUI send keys chose their transport with it (#0058).
`AccountState::new` loads the Graph config with `GraphConfig::load(..).ok()`, so an account that *is* a Graph account but whose config failed to load answers `false`, drops into the SMTP branch and sends the mail over whatever SMTP config the account happens to carry, from an identity Graph would have stamped differently.
The `Graph not configured` status written for exactly that case was unreachable, because the only way to reach it was for the account to be Graph with no Graph config, which is the condition the guard had just answered `false` to.
The guard now keys off `auth_method` alone and the missing config is the error (`tui::helpers::resolve_send_transport`).
A guard over "what is this thing" must not be conjoined with "did its optional setup succeed": the second question belongs to the branch, where its failure has somewhere to be reported.

## A shared status line is a last-writer-wins register, so it reports the slowest path and never the fastest failure

Three accounts sync concurrently at TUI startup and every one of them reports its outcome by writing `app.status_message` (#0068, #0071).
`perso` failed at IMAP login after 54 ms; `tum` and `assistant` finished fifteen seconds later and wrote `Fetch complete` over it.
The register does not lose a random writer, it always loses the fast one, and a failure that dies at authentication is always the fast one, so the arrangement systematically reports success and hides refused logins: seven weeks and roughly 2900 of them, in this case.
Adding a log line makes the failure recoverable after the fact; it does not make it visible.
The fix is that a per-entity outcome must be stored on the entity, not in a register shared with its peers, and rendered from there every frame ([src/sync_health.rs](../src/sync_health.rs), `AccountState::sync_health`).
Whenever N concurrent workers report into one slot, assume the slot shows the slowest one, and ask what the fastest one was trying to say.

## "It is only a cache" is a claim about a file, and one table in it can be the exception

The per-account store is dropped and rebuilt whenever its schema version moves or its `integrity_check` fails, which is safe because the server holds every message back (#0066).
The `outbox` sat in the same file and was deleted with it, although it is the record of what has already been submitted to a mail server and no sync can reconstruct it: a message accepted by SMTP but not yet copied to Sent disappeared, silently, and the v4 bump ran that path for every account at once.
Two things generalise.
A durability claim belongs to a table, not to the file the table happens to live in, so a disposable file needs its exception list written down next to the code that disposes of it ([src/store/rebuild.rs](../src/store/rebuild.rs)).
And any content-addressed store whose refcounts live in the disposable file leaks its whole tree on every rebuild, because the files outlive the counts; the drop has to sweep them or take the directory with it.

## A second doc-comment paragraph on a clap field reformats the whole subcommand's `--help`

Adding a rationale paragraph under the `///` line of a `Commands::Sync` field (#0071 review) flipped `mp sync --help` from clap's short help to its long help: every option grew a hanging description block, `--help` started advertising `(see a summary with '-h')`, and `tests/cli_help_snapshot.rs` failed with a 27-line diff for a change that touched no user-visible behaviour.
clap treats the first doc-comment line as `about` and everything after the blank line as `long_about`, and the presence of a long help on any argument switches that command's `--help` to the long format.
Explanatory prose that is not meant for the user belongs in a plain `//` comment above the `#[arg(...)]`.

## A SQLite scan does not skip a damaged page, it ends at one

Salvaging an outbox out of a store that failed `integrity_check` looked like a per-row concern: read the rows, log the ones that will not come back, carry the rest (#0066).
It is not, because `rusqlite`'s `Rows::advance` calls `reset()` on a step error and `reset` takes the statement, so after the first `SQLITE_CORRUPT` every later `next()` returns `Ok(None)`.
The loop's error arm runs once and the iterator then reports a clean end of table: 204 of 400 rows disappeared while the code counted zero discards and logged one skipped row.
An `Err` inside an iteration is the end of that iteration unless the API says otherwise, and a loop that treats it as "skip one, continue" silently truncates.
Reading a damaged table means addressing rows individually (`SELECT ... WHERE rowid = ?`, one query each, each seeking from the btree root), and counting what was reached against `COUNT(*)` or `MAX(rowid)` so the gap can be named instead of assumed to be zero ([src/store/rebuild.rs](../src/store/rebuild.rs)).

## A query with no `ORDER BY` has no "after the last row it returned"

The recovery built on the lesson above listed the rowids first and then re-read the positions the listing never reached, taking those to be the ones above the highest rowid it had returned (#0066 review follow-up 2).
The listing omits `ORDER BY` deliberately, so that the planner may serve it from the smaller `outbox_state` index instead of the damaged table btree, and that index is ordered `(state, rowid)`: a listing that stops mid-index has skipped rowids scattered *below* its own maximum, and every one of them was silently written off.
It looked correct because the test table held one state, where index order and rowid order coincide.
When a read is deliberately left unordered, the set it did not reach is the complement of what it returned, not a suffix, and the code that goes back for the remainder has to be written from the complement (`1..=MAX(rowid)` minus a `HashSet` of what was listed).
An unordered result read as if it were ordered is a bug that only the favourable test data hides.

## `lettre`'s `is_response()` does not mean "the server responded with an error"

The send path classified an SMTP failure as clean or ambiguous with `!(err.is_response() || err.is_client() || err.is_tls())`, on the reading that a response error is the server saying no in words (#0063).
It is not: `Kind::Response` is a reply that could not be *parsed*, while a 5xx refusal is `Kind::Permanent` and a 4xx is `Kind::Transient`, so every hard rejection fell through to the ambiguous branch and parked a row that the server had explicitly and finally refused.
The predicates that mean what they say are `is_permanent()` and `is_transient()`, and there is no public predicate at all for the distinction that would matter most, a TCP connect failure (`Kind::Connection`, nothing was sent) against an i/o error on an established stream (`Kind::Network`, the 250 may have been lost): both are only reachable as "none of the above".
When an error type's predicates are named after its internal variants, read the variants before writing the boolean.

## A WAL transaction that reads before it writes must begin IMMEDIATE

The outbox admission gate reads the open rows to decide whether it may insert one, inside a transaction opened with `rusqlite`'s `unchecked_transaction()` (#0063 review).
That begins DEFERRED, which takes the read snapshot at the first `SELECT` and the write lock at the first `INSERT`, and under WAL a writer that commits in between invalidates the snapshot: the insert fails with `SQLITE_BUSY_SNAPSHOT`, which `busy_timeout` does not retry because the transaction has already read stale data and can only be rolled back.
So the loser of a two-process race did not see the winner's row and be refused, it failed on the write, and the send path's fallback treated that failure as "the store is unavailable" and sent the message with no outbox row and no gate at all.
`BEGIN IMMEDIATE` (`Transaction::new_unchecked(conn, TransactionBehavior::Immediate)`) takes the write lock up front, so the two enqueues serialise and the second one reads what the first committed.
The second half of the lesson is about the fallback: an error path that downgrades to a less safe mode has to enumerate the failures it was designed for, because "everything else" will eventually include the one failure that means another process is holding the very lock the downgrade bypasses.

## Two derivations of one key drift, and the one nobody reads wins

The sidebar queried the store with the leaf of a `PathBuf` it built from the config (`mailbox_dir`), while the sync path handed ingest the configured name itself (#0064).
For `inbox`, `archive` and `sent` the two agreed, so nothing looked wrong; for an `[[mailboxes.extra]]` mailbox the path builder *slugified* the server name, so rows ingested under `Team/Reports` were listed and counted under `team-reports` and the mailbox appeared permanently empty, its quick-move destination wrote rows under a key sync never uses, and `mp dump-mailbox --mailbox Team/Reports` returned nothing.
The bug had been invisible for as long as it existed because no account here configures an extra mailbox, and the integration test that would have caught it had been written by ingesting under the slug, i.e. against the reader rather than against the writer.
When two sides of a boundary each derive the same key, the derivation belongs to one of them and the other reads it; a fixture that feeds the reader its own convention proves nothing about the writer.

## A diff computed over the download window answers a question nobody asked

The IMAP prune took the store's UIDs, kept the ones between the lowest and highest UID the fetch had just read, and deleted whatever the server had not listed in that range (#0072).
The clamp was there to stop a capped sync from deleting the backlog under its window, and it did, but it also made the diff blind in exactly the direction removals arrive: a message archived elsewhere is *absent* from the listing, so it cannot pull the window's bottom down to itself, and archiving the oldest mail first, which is what everyone does, put every removal below the clamp forever.
The fetch already held the complete answer and was throwing it away: `UID SEARCH ALL` enumerates the whole mailbox, and only the *download* is capped by `limit`.
The fix is to diff against the enumeration and keep one clamp at the top, `UIDNEXT - 1`, which is the line between a server-issued UID and a placeholder this client wrote ([src/imap_client/fetch.rs](../src/imap_client/fetch.rs), `vanished_uids`).
When a safety clamp is derived from a partial input, check whether the complete input was available in the same function; a clamp that hides a whole class of answer is a wrong query, not a cautious one.

## Coverage means "did the arrivals land", not "did the folder fit"

Gating the IMAP prune on the same condition as Graph's, every message found was downloaded, would have suspended it permanently: a quick sync's window is the last 100 UIDs of a mailbox that can hold 8000, so every capped pass reports a backlog it never intended to fetch and the gate never opens (#0072).
Graph gets away with the strict form because it downloads by id, so its backlog drains one window per pass; IMAP's window is positional and the backlog under it is skipped by design.
What the prune actually depends on is narrower: an inbox row may go because another mailbox ingested the copy the message moved to, and a move issues a fresh UID at the *top* of the destination, so the flag to compute is whether every UID above the mailbox's arrival mark landed ([src/imap_client/fetch.rs](../src/imap_client/fetch.rs), `arrival_coverage`).
When two backends share a safety gate, share the predicate and let each compute its own inputs; the flag's name travels, its derivation does not.

## A watermark recomputed from the store each pass measures the wrong thing after the first one

The IMAP prune gate held a pass back when a UID above the mailbox's high-water mark had not been ingested, and derived that mark afresh from `max(known)` every pass (#0072 review).
It therefore protected exactly one pass: bulk-move 300 messages into a mailbox whose quick sync downloads the top 100, and pass 1 defers correctly, while pass 2 stands on a mark its *own* ingest has just raised to the top of the folder, finds the 200 copies it never fetched sitting below it, calls itself complete, and prunes the source rows of messages that have no local copy at all and that a positional window will never go back for.
A gate whose input is recomputed from the state the gate's own action changes is a one-shot gate.
The mark is now persisted per mailbox (`sync_cursors.arrival_mark`) and the next pass is held to the lower of carried and derived, which is the only form that survives its own success ([src/imap_client/fetch.rs](../src/imap_client/fetch.rs), `arrival_coverage`).
Two exits keep it from becoming a deadlock: a pass that reaches through the mark clears it, and so does one where the missing arrivals stopped being listed.

## Gmail archives by removing a label, so the copy is not an arrival and no gate can wait for it

Pruning a row because the message moved rests on the destination mailbox ingesting the copy, and on servers that implement a move as `COPY` + `EXPUNGE` (Exchange, Dovecot) that copy arrives with a fresh UID at the top of the destination folder, where the same pass fetches it.
Gmail moves nothing: archiving removes the `INBOX` label and the copy in `[Gmail]/All Mail` keeps the UID it was given when it first arrived, which is usually far below the bottom of a capped window (measured: uid 1 against a window bottom of 234).
The arrival gate cannot help, because by its own definition, correctly, that copy is not an arrival.
The behaviour is therefore correct but asymmetric: the inbox row is pruned on the next quick sync and the archived copy is re-filed only by a full sync of the archive mailbox.
Anything written for users about removals converging "on the next sync" has to say so ([website/src/pages/faq.astro](../website/src/pages/faq.astro)).

## A conservative default answer, once persisted, stops being a default

The same arrival mark that had to be persisted to survive its own success (the entry above) then had to learn not to be persisted at first contact.
The mark is derived from what the mailbox is known to have held, an empty store knows nothing, and `high_water` answers `0` for an empty set, so the first capped sync of a mailbox bigger than the download window wrote a mark of `0`: the line that says every message the server lists must be in the store before any pass counts as complete, which a positional window of 50 or 100 never reaches, and which the carrying rule (`carried.min(derived)`) could never let rise again.
Because the prune needs every mailbox complete before it applies anything, one such mailbox held the removals of the whole account, and the schema bump that shipped alongside rebuilt every store, so the state was universal rather than rare (#0072 sweep review).
"Assume the worst when you know nothing" is the right answer for one pass and the wrong thing to write down, because a record of ignorance is indistinguishable from a record of a real obligation.
The fix is to make the two distinguishable rather than to soften the mark: no cursor row is first contact, where everything the server lists is backlog and nothing is owed, while a cursor row is history even when every local row is gone, and its recorded top (`sync_cursors.last_uid`) is what a mailbox emptied elsewhere and then bulk-moved into is measured against.
Before persisting a value a later run will be held to, ask what it means when it was computed from no information; if that reads the same as a genuine obligation, it is the absence that has to be representable ([src/imap_client/fetch.rs](../src/imap_client/fetch.rs), `arrival_mark`).
## A lifecycle with no terminal state leaves its dead ends on disk

A draft can be created, edited, approved and sent, and nothing deletes one (#0073).
`mp delete` takes a received selector, `mp://<account>/<mailbox>/<message-id>`, and a draft has neither a mailbox nor a message, so the grammar cannot express the request at all; the TUI meanwhile binds `d` once for every view, and `Action::Delete` hands `selected_email_ref()` to a store mutation that finds nothing to prepare, which reaches the user as `Delete failed: nothing to delete` ([src/tui/actions.rs](../src/tui/actions.rs), `Action::Delete` and `delete_msgs`).
The gap stayed invisible while send removed the file on its own, and appeared only on a machine upgraded from a version that did not, where nine `status: sent` drafts had no supported way out.
The index side needs nothing built: `mp draft list` re-scans the drafts directory and drops the rows whose file is gone, so removing the file is the entire missing operation.
A key bound once across every view is a promise made in every view, and the action behind it has to resolve per view or the binding lies in all but the one it was written for.

## A flag column with one flag in it invites code that writes the string, not the flag

`messages.flags` held `\Seen` or the empty string, and every writer treated it as a boolean spelled out in SQL: `set_read` wrote the literal `"\\Seen"`, `apply_seen_flag` overwrote the column with it, ingest derived it from one bool.
That is exactly right until a second flag exists, at which point every one of those writes silently erases what it does not know about, and the erasure is invisible because the next sync restates the server's answer and hides the local loss (#TKT-0051).
Adding `\Answered` and `$Forwarded` was therefore not a matter of writing two more tokens but of making every writer read-modify-write through one parsed type (`types::MessageFlags`), and of splitting the sync entry point in two: IMAP states the whole flag set and may replace it, Graph knows only `isRead` and may merge one bit.
A column that encodes a set has to be written as a set from the first flag onwards, or the second one arrives as a bug in code nobody thought was about flags.

## The flag column is a cache, which is what makes a second flag free

The axis needed no schema bump, and the reason generalises: pass 1 of every IMAP sync fetches `FLAGS` for the whole download window, so a store that has never heard of `\Answered` fills the column in on the next pass with no migration and no re-download.
A bump would have rebuilt every store and cost every user their backlog for a column that was already there and already refilled from the server on a timer.
Before bumping `SCHEMA_VERSION`, check whether the new state is something the server restates anyway; if it is, the additive write is the whole migration.

## Gmail accepts the `$Forwarded` keyword and hands it back as a custom flag

Measured live on a Gmail account (#TKT-0051): `UID STORE +FLAGS ($Forwarded)` is accepted, survives, and comes back from `FETCH FLAGS` as `async_imap::types::Flag::Custom("$Forwarded")` rather than as any system flag.
`\Answered` round-trips as `Flag::Answered`, which is what a reply sent from any other client sets, so the answered state syncs both directions without anything mailypoppins-specific on the wire.
Read keyword matching case-insensitively and accept `\Forwarded` as well: the keyword is registered as `$Forwarded` (RFC 5788) but not every server spells it the same way, and only one spelling should ever be written.

## A capability deleted by a rewrite leaves no failing test behind it

Every received message was a `.md` file until the store cutover (#0037), and `$EDITOR` on a list row opened that file.
The cutover deleted the files, the `EditCurrent` arm was rewritten to decline on a received row, and a comment was added saying the decline was permanent "because nothing is coming that would make it work" ([src/tui/actions.rs](../src/tui/actions.rs), `Action::EditCurrent`).
Nothing was broken by that in the sense a test can see: the store was truth, the preview pane still rendered the message, and the decline was honest about the file.
What was lost was the affordance, and it stayed lost for months because a rewrite that removes a mechanism removes the thing that would have complained about it (#0075).
The rendition was ten lines away the whole time: the same flow already materialised the browser `.html` and the invite `.ics` out of the store on demand, so the message itself was the one artifact with no rendition.
When a rewrite makes a mechanism impossible, write down what the mechanism was for, not that it is gone; the second is a fact about the code and the first is the thing that still has to be answered.

## A 0444 rendition has to be removed before it is rewritten

The read-only message view is written mode 0444 so `$EDITOR` opens the buffer read-only, and it lands in the per-row materialisation directory keyed by row id, so opening the same message twice targets the same path.
The second write then fails on the mode the first one set, and `fs::write` truncating an existing file gives no way around it.
Remove the file first and treat `NotFound` as success ([src/tui/actions.rs](../src/tui/actions.rs), `write_readonly`); the rendition is rebuilt from the store on every open, so there is nothing to preserve, and a stale copy surviving a rebuild would be worse than the failure.

## A value written into a double-quoted YAML scalar has two dangerous characters, not one

`draft::source_message_id` dropped a `Message-ID` containing `"` and wrote everything else into `in_reply_to: "<...>"` (#TKT-0051 review).
A backslash is an escape inside a double-quoted YAML scalar, so `<a\b@x>` is read back mangled as `<a\u{8}@x>` and `<a\qb@x>` is not a valid escape at all: it fails the scan, which fails the *whole draft's* parse, and the reply then disappears from the drafts index with only a log line behind it (the silent-skip mode #0064 named).
Wherever a header value is interpolated into a quoted scalar rather than serialised, both `"` and `\` have to be handled, and the same holds one layer out for an IMAP quoted string, which escapes exactly those two characters (RFC 3501 section 4.3).
Dropping the value beats escaping it when the value only exists to be looked up again, and a `Message-ID` carrying either character is not one a server issued.

## Parallel network fetch is safe only if it never touches the store

Sync got a per-mailbox parallel fetch (#0005), and the temptation is to parallelise the whole loop, fetch and ingest together.
That loop carries the #0072 prune gate, the arrival marks and the deferred second prune pass, all of which depend on ingest happening serially in target order: inbox before archive before sent, so a message archived elsewhere has its destination row before its source row is pruned.
The change that keeps every one of those invariants is to split the loop into three phases and make only the middle one concurrent: read each mailbox's skip list from the store serially, fetch every mailbox in parallel with no store access at all, then ingest serially in target order exactly as before.
The concurrency runs on `futures::stream::buffered`, not `buffer_unordered`, because `buffered` yields its results in input order however the fetches finish, so the serial ingest still sees its mailboxes in target order and the SQLite single-writer discipline is never in question.
The load-bearing property is that swap, and it is one identifier, so it is pinned by a test that stalls the first future longest and asserts the output still comes back in order.

## A read-side jump across mailboxes needs a one-shot target the async load consumes

The conversation overlay (#0008) opens a message that may live in another mailbox, but a mailbox switch does not load synchronously: `switch_mailbox` on a cache miss shows an empty list and queues a background walk that lands later as `BgResult::MailboxLoaded`.
So "select this row" cannot be a single post-switch line; the target is parked on `App::pending_select` and consumed in two places, the cache-hit tail of `switch_mailbox` and the `MailboxLoaded` handler after its own cursor restore.
`consume_pending_select` clears the target only when it finds the row, so the parked value survives the async gap yet never lingers to hijack a later unrelated switch, because the row it names is always in its own mailbox's listing.

## row_columns is shared, so a new column shifts every hand-indexed extra column after it

Adding `thread_id` to `store::read::row_columns` shifted the trailing invite `EXISTS` predicate from index 12 to 13, and `row_from_sql` was updated to match.
The trap is `list_invites`, which appends one more column (`b.hash`) to the same shared `row_columns` string and reads it by a hard-coded index that was one past the end: that index moves too, and nothing but a runtime `Invalid column type` panic flags it, since the query still compiles.
Any column added to `row_columns` has to be chased into every query that concatenates extra selected columns onto it and reads them positionally.

## A wrong-store lookup can print a right-looking error, so parse the selector's account before opening any store

`mp delete mp://tum/drafts/<id>` under a non-tum default failed with `no match for <id> in the drafts index of tum/drafts`, while `mp delete -A tum <same>` succeeded (#0073 follow-up).
The selector parser already lets an `mp://<account>/…` segment override `-A`/the default, but every command in `main.rs` opened its store from the pre-chosen `account_config` *before* parsing, so a cross-account selector was resolved against the wrong account's index; the miss then formatted the scope from the query's own account (`tum/drafts`), naming the account the caller asked for while having searched a different one.
The error looked correct because it echoed the selector, which is exactly what made the bug hard to see: the fix is to resolve the account from the selector first (`account_for_selector`) and only then open the store and, for received mail, load the server credentials.
Where a command binds its transport before the selector is parsed (`mp draft send`, `mp event respond` on an invitation mail), a cross-account selector cannot be honoured cheaply, so it fails loudly with "selector names account X but this command is bound to Y" rather than acting on the wrong account.

## A skipped draft is invisible, so the scan has to hand the skip back as data, not a log line

The drafts index catches an unparseable `.md` file and keeps refreshing the rest (one bad file must not hide the other twenty), but the original catch was `Err(e) => log::warn!(...)`, which dropped the file with no row and no signpost: the draft vanished from the TUI Drafts list and `mp list` while sitting on disk (#0080, the "my draft disappeared" report).
The fix is the same shape the id-collision case already used: `refresh_reporting` returns the skipped files (path plus a one-line parse error) beside the collisions, so a caller can put the broken file back in front of the user instead of the log swallowing it.
`mp draft list` prints them after its listing and the TUI shows each as an error row.
The row is carried on a typed `EmailEntry::skip` field rather than the `(msg: None, draft_id: None)` pair, because that pair already means "server-search hit" everywhere in the action layer; overloading it would have let a skip row reach the wrong handler, so the third kind of row is its own field.

## A cursor-highlighted row hides its own foreground colour in a golden frame

The golden-frame style legend records `fg:error` now, and a parse-skipped draft row is drawn in it, but the drafts frame parks the cursor on that row so the preview can show the parse error, and the table's `row_highlight_style` (bg:surface + fg:selection) wins on the cursor row.
So the error colour does not appear in that row's style run at all; it is proven instead by the calendar frame, where a cancelled event's `cancelled` label is the same `fg:error` off the cursor, and by a `list_row_style` unit test.
When a frame needs to prove a row's own foreground, the cursor has to sit somewhere else, because the highlight is a full restyle, not an overlay.

## A backoff gate keyed on wall-clock `updated` makes a test that passes a small synthetic `now` a silent no-op

The durable queues stamp every row `updated = unix_now()` and gate a retry on `updated + backoff_secs(attempts) > now` (`src/outbox.rs`, `src/pending_ops.rs`).
A fresh row has `attempts = 0`, so the backoff is `0` and the row is eligible the instant `now >= updated`, which in production it always is because the drain passes `unix_now()`.
A test that enqueues a row and then drains with a tidy synthetic clock (`now = 10_000`) trips over the fact that `updated` is a real ~1.7e9 timestamp: `updated + 0 > 10_000` is true, so the row is treated as still backing off and the drain silently processes nothing, `completed == 0` with no error.
The gate is correct; the test's clock was below the row's real one.
Drive these drains from `unix_now()`-relative offsets (`unix_now() + 10` for immediate eligibility, `base + N * 10_000_000` to step past successive backoff windows), because the state transitions that stamp `updated` (`bump_attempt`, `park`) also use the real clock, not the `now` the drain was handed.
When a scheduler mixes an injected clock (the drain's `now`) with a wall-clock one (the row's `updated`), a test has to speak the wall-clock one or its rows look permanently not-yet-due.

## A succeeded server op that crashes before its queue row retires must converge on replay, or it surfaces as a false failure

The durable mutation queue (`src/pending_ops.rs`) commits the local write and the op it owes in one transaction, then a background drain runs the server op and retires the row.
The dangerous window is server-op-succeeded-then-crash-before-retire: on restart the row is still `queued`, the drain replays the op, and the message is already gone from the source folder.
Some backends reported that not-found as a plain `Err` (`imap_client::move_email_on_server` / `delete_email_on_server`, `graph::mark_read_graph`) while others returned `Ok` (the IMAP flag ops, `graph::move`/`delete`), so a replayed IMAP move retried to `MAX_ATTEMPTS`, parked a *succeeded* op as `failed`, and the drain's rollback moved the local row home: local diverged from the server until the next full sync, and a completed move was shown as failed.
The "idempotent by Message-ID, a no-op on both backends" claim in the module doc was simply false for those three paths.
The fix is a typed not-found signal, not string matching: the backends return `ops::NotFoundOnServer` and the drain treats it as a converged replay (retire the row, no rollback), while every other error stays a genuine failure that rolls back once the budget is spent.
Keep the typed error's `Display` byte-identical to the old `anyhow!` text so direct CLI/TUI callers still show the user the same "not found" message; the split is drain-converges vs caller-errors, decided by `NotFoundOnServer::is_in`, not by changing what the backend prints.
Test honesty matters here: a fake executor scripted to return `Ok` on replay validates the harness, not the backends, and hides exactly this blocker, so the crash-replay test must script the real not-found and assert convergence, paired with a genuine-error test that still rolls back.

## The same not-found is a converged replay for the background drain but a real error for the synchronous CLI

Wiring the consumers onto the queue (#0039 piece 4) surfaced that the not-found policy is caller-dependent, not a property of the op.
The background drain (`pending_ops::drain`, used by the TUI and the sync-tick `resume_account`) converges a `NotFoundOnServer`, because it cannot tell a genuine miss from a crash-replay of an op whose server half already landed, and converging is the only choice that does not surface a succeeded op as failed.
The CLI cannot converge blindly: a synchronous caller runs the op once in the process that enqueued it, so its not-found is never a crash-replay, and it means something only once the op's goal is asked.
So the CLI does not use the converging drain at all: `pending_ops::run_and_settle` enqueues, runs the single owed op, retires on success and rolls the local half back on failure.
Its one exception is a source folder with no copy of the message left (`NotFoundOnServer::none_left`), which means another client moved or deleted it before the next sync (PERSO-245): a delete has reached its goal and counts as done, while a move fails with "already moved or deleted elsewhere; the next sync will show where", because success would hide where the mail went.
The flag has to be set by the backend, not inferred from the not-found: a folder that still holds copies other rows stand for also returns a not-found, which the drain converges as a replay, but a settle there may be about to call a twin's delete done.
So the queue is one seam with two settle policies (`drain` converges, `run_and_settle` reads the op's goal), and the discriminator is which entry point the caller picked plus what the backend saw in the folder.
Keep `run_and_settle` testable offline by splitting the settle decision (`settle(store, blobs, row, outcome)`) from the one `await` that produces the outcome; the decision is what a not-found regression needs to exercise, and it needs no live backend.

## A settled op must be out of the drain's reach from the commit that creates it

`run_and_settle` used to run a `queued` row without the engine turn, so a sync tick that started while the op was on the server drained the same row and ran it again (PERSO-236).
The tick that does it is the one the op itself wakes: a move changes INBOX, IDLE wakes the watcher about 40 ms later, and on a fast server both sessions `UID SEARCH` the source before either expunges, so both `UID COPY` succeed and the destination holds two copies.
Taking the engine turn in the settle would close the race but refuse that very tick its sync body, so the move's own change would wait for the next periodic tick.
Claiming the row after the commit (`queued` to `running`) leaves a window between the two statements in which a drain can claim it first, and then the settle has to wait on the drain's verdict.
The fix commits a settled op as `settling` in the same transaction as its local write (`Runner::Caller`), so no drain ever sees it owed, and the drain hands a `settling` row back as `queued` only when no `SettleScope` over that store is open in the process, which is the only process that settles.
A regression for a race like this needs both runners in one test: `tokio::join!` the settle with a drain on a second store connection, and hold the settle's fake server call until the drain has finished, so the interleaving is the reported one rather than whichever the scheduler picks.
Taking an op out of the drain's queue also takes it out of the drain's ordering: a later `queued` op on the same message (a star, a second move) must wait for the older `settling` one, keyed by `target_message_id`, or it runs against a folder the message has not reached yet and a flag op's not-found is retired as done.
The ordering has to hold in both directions: an older `queued` op on the message must reach the server before the newer settled one (PERSO-241).
The caller waits for it rather than running it, because the drain claims nothing per row, and a caller that took a `queued` row over could run it while a drain that had already listed it runs it too.
In a test of such a wait, bound the stand-in drainer's wait for the nudge (`tokio::time::timeout`), so that with the fix reverted the test fails on the server order instead of hanging.
The wait's clock has to stop while no drain can run: a sync tick holds the account's turn for its whole body (160 s on a full sync) and drains only at its head and its tail, so a settle that counted its 60 s from the nudge refused an op the tick's tail drain was about to run.
The settle probes the turn (`AccountRuntime::turn_held`, a `try_lock`) and spends patience only while it is free, under an overall ceiling, since a held turn can last as long as the tick does.
A waiting caller also blocks the recovery of what it waits for: its own `SettleScope` keeps every drain from handing an orphaned `settling` row back, so an op a dead caller left on the same message is never run while the caller waits; the settle hands orphans back itself before it opens its scope.

## Holding an op behind a refused one decides what its rollback does to it

The drain kept the ops on one message in order only behind an older `settling` op, so a move the server refused once waited out its 30 s backoff while a star queued after it ran first, against the folder the move had not reached (PERSO-243).
Holding the star back is the easy half; the hard half is the star's fate when the move is refused for good.
Running it then is wrong: it names the folder the refused move put the message in, so it searches the wrong folder and a not-found is retired as done, and the move's rollback has already overwritten the star's local half.
A move's rollback restores a whole snapshot (a mailbox and UID) taken when its own op was committed, so rollbacks only compose in reverse: the later ops on the message are undone newest first, then the refused move, and parked `failed` unrun.
Undoing oldest first restores the later snapshots last, which brings back a folder the message never reached.
Only a move justifies the cascade, since only a folder change makes the later ops wrong: after a refused star, a later archive is still right and must run, and rolling it back with the star undid a move the user asked for.
Once a refused op no longer takes the later ops with it, a flag rollback that restores the whole flag string it snapshotted wipes every bit written since, such as the `\Answered` of a reply sent while the star waited; it has to put back only its own bit.
That in turn breaks a chain of toggles on one flag: a later toggle still owed holds the local bit, and its rollback snapshot was taken over the refused write, so the refused toggle leaves the bit alone and rewrites that toggle's snapshot to the value from before it (`roll_flag_back`).
A held op spends no attempt and starts no backoff, or a slow server would spend its budget while it never ran; its rollback-on-refusal is not counted as an attempt either.
A regression for the order needs two later ops whose snapshots differ (a star then a read toggle, or two moves), since a single later op restores the same state either way.
The drain is not the only place an op is refused for good: a caller's settle discards its refused move too, and the drain holds a star queued behind that `settling` move just as it does behind a `queued` one, so the settle has to take the later ops with it through the same code path, or the star outlives the move it was committed against.
It also has to report them, which sharing the code path does not give for free: the drain counts the ops `refuse` parks among its failed ones, which reach the clients as `mutations.rolled_back`, while the settle dropped the list, and the drain then skips a parked row, so a star the TUI queued was undone with no client told; the settle now names them on its error (`LaterOpsUndone`) and the daemon announces their count.
The key that groups the ops of one message, `target_message_id`, stops naming that message at a delete: `messages.id` has no `AUTOINCREMENT`, so deleting the newest row hands its id to the next mail, and the new mail's star waited behind the old mail's delete in backoff and would have been rolled back with it (the same reuse that bit the contacts index in PERSO-234).
Nothing can follow a delete on its own message, so a delete orders nothing after it, and the ops after a refused move stop at the first delete among them; this needs no schema change.

## A rollback that lists what to undo has to undo it in the same transaction

The cascade of PERSO-243 listed the ops queued after a refused move, then rolled each back and the move last, each in a transaction of its own (PERSO-249).
A daemon command runs on its own task with its own store connection, so it could commit an op between the listing and the rollbacks, against the archive the move had put the message in: unlisted, it was never rolled back, and once the move's rollback put the message home it ran against the archive, was retired as a converged not-found, and the user's star or move was dropped without a word.
The fix is one `BEGIN IMMEDIATE` around the listing, every rollback and the refused row's own settle (`refuse`), with each rollback under a savepoint so a failing one leaves nothing half done; a command then commits before the refusal, where the listing sees it, or after its rollbacks.
The listing has to take the `settling` ops too, and the waiting caller has to read its own row after the older ops at every poll: an older op stops being owed in the very transaction that parks the newer one, so a caller that checked only the older ops ran its op against the state the refusal had just undone.
A test drives the window with a test-only hook between the listing and the rollbacks that commits from another thread; split the transaction there and it fails.
The transaction orders the commits, not the reads the command built its op from: `mutations::addressing_of` and the daemon's `address` read the row before `apply_*` opens its own transaction, so a command that read the moved state during the refusal still commits an op addressed to it afterwards.

## A listing is older than the store's own moves, and the op that would say so may already be gone

The sync reads its skip lists, lists the server, then ingests; a local move or delete can commit anywhere in between, and its server half lands later still (PERSO-240).
A listing taken before the server half landed shows the source copy under a UID no row holds any more, so ingest wrote it as a new row: two `mp move` legs back to back left a stale inbox row beside the moved one, and a delete in the window brought the message back.
Checking the queue at ingest is not enough, because the op is deleted the moment it retires, which can be between the listing and the ingest: the store then holds no trace of where the message was.
What answers it is a watch the pass opens before its first store read: the moves and deletes owed at that moment, plus a journal of every one committed while it is open, written inside the committing transaction so ingest, asking inside its own, cannot see the row gone without the entry.
The refusal is keyed on the folder the op takes the message out of and on the copy it names by UID, or on its Message-ID when the row was still on its move sentinel and the op names none, so a genuine second copy is ingested at once in the first case and at worst deferred to the next pass in the second, never hidden.
The Graph pass has the same window, since its listing is also taken after it reads which messages a folder holds, and asks the same watch by Graph item id (PERSO-245); a pass that withheld an item must not mint a delta token, because the token claims the store held the whole folder, and a twin the departure covered by its Message-ID would then never be listed again.
The watcher had the mirror-image blind spot: IDLE hears only what happens while it runs, so a change landing during the tick it woke was never heard; each round now compares its SELECT with the state the last round left.

## Naming a copy by UID turns a stale UID into a silent converge

An op that names the row's copy by UID (PERSO-238) cannot be fooled by a twin, but a UID can go stale without a UIDVALIDITY change: another client moves the message out and back, and the folder's one copy has a new UID.
The UID search then misses, the miss reads as not found, and the drain retires a not-found as a converged replay, so the local move stood, the server copy stayed and the next sync brought it back, where the old `Message-ID` search had simply found the copy.
Falling back to that search is only safe with what the store knows: the op carries the UIDs bound to the row's twins in the folder, and takes the folder's copy only when it is the only one and no twin stands for it.
A miss is a converged replay only when a completed run explains it; for a move that is the message already in the destination with nothing of the row's left in the source, and any other miss must surface as an ordinary error, which the drain retries and rolls back, rather than as a not-found.
The departures watch had to learn the same fallback (PERSO-246): it withheld only the op's own UID, so a sync listing the renumbered copy wrote it as a new row until the move landed and a later pass pruned it.
Recording the UID the server half acted on would not have closed it, because that half may resolve the copy after the ingest that asks, and is not even running when the op is merely owed; the watch has to answer from the listing the pass already holds, by the rule the server half will apply to the same folder: the op's UID is gone, and the copy is not one listed beside a twin row's.

## The stale-UID fallback does not carry over to Graph, because Graph twins have no rows

The Graph ops looked a message up by `Message-ID` across the whole mailbox and acted on the first item listed, so a delete from the inbox could take the copy filed in Archive (PERSO-245); the fix looks in the op's own folder and names the row's item by its Graph id.
The IMAP rule for a stale handle, take the folder's one copy when no twin row stands for it, is wrong on Graph: the store keys a Graph row on a hash of the `Message-ID`, so a folder holds one row per message and a twin has no row, no id in `siblings`, and looks exactly like the row's own copy under a new id.
A replay of a move that landed would then move the twin too, the PERSO-236 double move, so a Graph op whose id the folder no longer holds acts on nothing, and the next listing rebinds the row.
Graph's default id changes on every move, so it cannot be recorded once at ingest like a UID: each listing writes it again for every row of the folder, a local move clears it, and an op on a row with none acts only on a folder that holds one copy.
Immutable ids would survive moves, but asking for them changes the id every listing, download and attachment request returns and takes, which is not a change to make without a live account to try it on.

## Not every queued op has a rollback, and the post-send flag is the one that must not

The durable queue's failure policy is "roll the local half back to the server's truth and park the row as `failed`", which is right for a move or a read toggle: the user asserted a wish, the server refused it, so the wish is withdrawn.
The post-send `\Answered` / `$Forwarded` bit (#0076) is a different kind of statement.
It does not assert a wish; it records a fact, that the reply left the building, and no `UID STORE` refusal makes that fact untrue.
Rolling it back would replace a true local statement that the next sync can correct with a false one, on the tail of a delivered send, which is the last place an automatic undo belongs.
So its rollback is `Rollback::None` and its convergence is the sync, which restates every flag the server holds over the whole window.
The generalisation: pick a queued op's rollback by asking what the local write *means*, not by copying the neighbouring kind's.
A wish-shaped write rolls back; a fact-shaped write never does.

## Bookkeeping that rides the send path must be enqueued, never dialled

The same #0076 pass moved that flag write off the send path entirely, and the reason is worth keeping.
The old shape opened a connect-TLS-login-SELECT IMAP session per mailbox the source was filed in, inline, after a successful `send_draft`, so a message held in inbox, archive and sent cost three sequential logins on the tail of every reply, multiplied per draft by `mp send-approved`.
The invariant it had to preserve is narrow and absolute: bookkeeping may never fail, delay or re-send a delivered message.
Inline best-effort satisfies it only by swallowing every error, which also means the write is simply lost when it fails.
Enqueuing satisfies it better: one `COMMIT` on the send path, no network at all, no `outbox` row touched so the exactly-once submission marker (#0063) cannot be reached from here, and the failure is retried by the drain instead of dropped.
The offline pin for "a failed flag never re-sends" is to record a real submission, drive the flag op past its retry budget, and assert the outbox row keeps its terminal state and `sweep_pending_sends` finds nothing resubmittable.

## A fake backend only earns its keep if the failure it fakes is the failure the code has

Extracting the `SyncBackend` seam (#0059) put the sync loop under test, and the first three engine tests passed for the wrong reason.
They handed the ingest path bytes like `b"not a message"` to stand in for a message that downloads and will not write, and `mailparse` accepted every one of them: garbage with no colon, no headers, invalid UTF-8, even an empty slice all parse into an email with `(unknown)` senders.
The tests were asserting on a *successful* ingest of nonsense.
The one shape `parse_rfc822_to_fetched_email` actually rejects is a header block that opens with a continuation line (a leading space), which is what the fixture uses now.
The generalisation for any fake: assert that the fake's failure path is reached, not merely that the outcome you expected appeared, because a lenient parser turns "this must fail" into a test that pins nothing.

## A pooled IMAP session's real hazard is the response nobody read to the end

Making sessions persistent (#0041) looks like a lifetime problem and is actually a stream-framing problem.
IMAP is a single ordered byte stream with tagged responses, so a command whose response was abandoned half-read leaves bytes in the socket that the *next* borrower decodes as the answer to its own command: a `SEARCH` result read as a `FETCH`, a `BAD` attributed to the wrong request, or a hang.
`async-imap` makes this easy to hit because several commands return a `Stream` (`uid_fetch`, `uid_store`, `expunge`, `list`) and dropping it early is silent and legal.
So the pool's load-bearing rule is not the idle timeout or the `NOOP` probe, both of which only catch a *dead* connection; it is that any borrower whose operation returned `Err` poisons the session instead of returning it.
Poisoning a healthy connection costs one reconnect, which is exactly what the code did before the pool existed, so the conservative side of that trade is free.
The generalisation: when you start reusing a protocol connection, the new invariant is "the stream is at a known boundary", and every early return in every call site is a place it can be violated.

## Read a client library's command builder before designing around its API

The `CHANGEDSINCE` spike in #0041 was scoped as "the only unconfirmed detail" and took one `grep`: `async-imap`'s `uid_fetch` is `format!("UID FETCH {} {}", set, query)` with no validation of `query`, so an RFC 7162 fetch modifier is just the tail of the query string and needs no API support at all.
Two adjacent findings came from the same read: the response parser already decodes the `MODSEQ` item that CONDSTORE adds to every `FETCH` reply, so enabling it does not break the existing decode, and `select_condstore()` exists and fills `Mailbox::highest_modseq`.
The habit worth keeping is reading the vendored source in `~/.cargo/registry` before designing around a crate's surface, because the answer to "can I express X" is usually visible in one `format!` and is rarely in the docs.
The corollary is a limit on what that buys: `mock_stream` is private and `ImapSession` is monomorphic over our own TLS stream, so there is no seam to script a fake server through, and the wire form can only be pinned by testing the command builder, not the conversation.

## A resume token is not an observation, and a shared UPSERT must not treat it as one

`record_mailbox_cursor` wrote every column unconditionally from the caller's struct, which is right for `last_uid`, `uidnext` and `exists` (each pass observes them afresh) and wrong for `highest_modseq` and `deltalink`.
Those two are produced by one path and passed as `None` by every other, so the first full-window sync after a CONDSTORE sync erased the resume point, the next pass found NULL, fell back to the full window with no error, and the delta would have oscillated forever.
The tell is the type: an `Option` column whose `None` is produced by callers that *have no opinion* rather than callers that *observed nothing*, which means `None` cannot mean the same thing as it does for the columns beside it.
`COALESCE(excluded.x, x)` fixes it, and then a second, explicit path has to exist for the one case that must genuinely clear the token, here a UIDVALIDITY reset invalidating the modseq.
Caught in review before a real modseq was ever written; a bug of this shape is invisible once shipped, because its symptom is a fast path quietly not being taken.

## A delta that cannot name what it deleted must hand the deletion back, not guess

Microsoft Graph's `/messages/delta` reports a deletion as an entry carrying Graph's own message `id` and `@removed`, and nothing else.
The store keys a Graph row on `ingest::graph_uid(internetMessageId)`, which that entry does not carry and which the server will not sell back for a message it has just deleted, so the removal cannot be resolved onto a row at all (#0042).
The two tempting answers are both wrong: dropping removals on the floor makes deleted mail immortal locally, and persisting Graph's id per row to resolve them is a schema column and a store rebuild for every account bought for deletion *latency* rather than correctness.
What shipped instead is escalation: a pass whose delta reports any removal throws the change set away and enumerates the folder, so the prune keeps its existing `known − enumerated` source of truth and every coverage gate around it sees unchanged inputs.
The generalisation for any incremental protocol: check early whether its change events carry the identity *your* store is keyed on, because a delta that can add but cannot subtract is only half a sync, and the honest half is the one that falls back.

## What an incremental resume token asserts is a property of the *store*, not of the server

`HIGHESTMODSEQ` and a Graph `deltaLink` both look like server bookmarks, and reading them that way is how a delta path silently skips messages.
The load-bearing statement is about the local side: "at the moment this token was minted, the store held everything the mailbox listed".
Once that is the definition, three rules follow mechanically and stop being judgement calls: only a pass that covered the whole mailbox *and* wrote every message it found may mint one (#0041's `modseq_to_record`, #0042's `may_record_delta_token`), a token minted with a `$deltatoken=latest`-style shortcut must be taken *before* the listing it is stored alongside rather than after, or the window between the two is swallowed for good, and the ingest-failure bound has to reach the token as well as the prune gate (#0074), because a message the store will never accept would otherwise hold the resume point still for ever.
The same definition is what makes the discard rule trivial to write: any doubt at all, expiry, a page cap, a chain that ends with no resume point, a folder identity that changed under the token, drops it, because a delta that did not complete is indistinguishable from one that skipped a message.

## Every backend's incremental path needs a UIDVALIDITY equivalent, and Graph's is the folder id

A Graph delta token is bound to a folder *id*, while the config names a role (`archive`) and the client resolves it to a well-known name or a path.
Those are different identities: an `Archive` deleted and recreated in Outlook is the same name and a different folder, and a stored token that outlived that is a token for a mailbox that no longer exists.
Graph would answer it with a 404 or a 410, which the fallback catches, but depending on a server error for a local invariant is how the #0004 class of bug gets in, so #0042 reads the folder id (`$select=id`, one small GET per target) and stores its hash in the `uidvalidity` column, which is the analogous column on purpose.
Whenever a backend gains an incremental path, the question to ask before the token is designed is "what renumbering or re-creation makes this meaningless", and the answer belongs in a column the client checks itself.

## A contentless FTS5 index is a query surface waiting for a translator, not a search feature

`messages_fts` shipped with #0038 and was maintained correctly from day one: written in the same transaction as the `messages` row, deleted from every delete path (`delete_row`, `apply_delete`, the prune through `delete_by_uid`).
So #0043, "FTS5 full-text search", found scope items 1 and 3 already done and the whole of the remaining work sitting in the two things nobody writes down: how a user's typing becomes a MATCH expression, and how the answer is ranked.
Both are traps if skipped.
Handing user input straight to `MATCH` makes ordinary typing a syntax error (`c++`, `(draft)`, a trailing `AND`, one stray quote), and the fix is not escaping but wrapping: every term becomes a double-quoted FTS5 string literal, in which only `"` is special and is escaped by doubling, and the terms are joined by whitespace because FTS5's implicit operator is already `AND`.
Ranking is the same shape of omission: without an explicit `bm25()` in the `ORDER BY` the rows come back in rowid order, which reads as "sorted by nothing", and the weights are where the product decision lives (subject 10, sender 5, body 1: a word in the subject outranks the same word buried in a quoted reply chain).
The generalisation: an index is not a feature until something translates a question into it and orders the answer.

## Contentless FTS5 constrains the API more than the storage

`content=''` with `contentless_delete=1` buys the delete-by-rowid that external-content could not give us, and it takes three things away that a search feature usually assumes.
`snippet()` and `highlight()` fail outright, so the result rendering has to come from the joined `messages` row (its stored `snippet` column) rather than from the index.
`SELECT`ing an indexed column fails too, so a `MATCH` query is only ever a rowid producer, and the join is mandatory.
And there is nothing to rebuild the index *from*: the body text lives in a blob and the index keeps no copy, so `INSERT INTO t(t) VALUES('rebuild')` is not available and no repair path can exist.
That last one is only acceptable because the store is a cache with a drop-and-rebuild contract; what #0043 added instead of a repair is `store::search::index_drift`, two `NOT IN` counts that make the row/index invariant *checkable* in a test rather than merely asserted in a comment.
The rule of thumb: pick contentless when the content has another home and the file is disposable, and expect to pay for it at the API boundary, not in the writer.

## The literal words of an old ticket lose to a documented decision made after it

#0043 was written before #0038 and says "the `\` search path queries FTS5 instead of streaming files".
By the time it was implemented the `\` path no longer streamed files: it was an incremental, case-insensitive *substring* filter over the loaded mailbox, and `src/tui/app/types.rs` carried a written rationale for why it must not be served by FTS5 (token matching changes the result set for exactly the queries that mode exists for, a fragment inside a word, punctuation, a partial address, and none of it survives translation to a MATCH expression per keystroke).
Implementing the sentence would have regressed a deliberate decision to satisfy a ticket whose premise had expired.
The habit: when a ticket's scope item names the *mechanism* of a surface, re-read that surface before believing the item, and when the code disagrees with the ticket, the one with the dated reasoning next to it wins; the ticket close-out then records which item was superseded and by what, so the next reader does not re-litigate it.

## A random hex id written into YAML is a number once every thousand drafts

`drafts::new_id` minted 16 random hex characters and the index wrote them into the draft's frontmatter unquoted.
`8808e70039225152` is a valid YAML float in scientific notation, so the `Option<String>` field deserialised to `None` and the next refresh minted a *different* id, silently changing the draft's identity; a 16-digit id is an integer, which fails deserialisation and drops the draft from the index entirely.
About one id in a thousand has one of those shapes, so it surfaced as three unrelated-looking tests failing intermittently on unrelated commits, and the standing hypothesis for two years of it was a temp-dir/env-var race between parallel tests (#0077's own title).
The tell that it was not a race: every symptom was reproducible from a *single* file with no concurrency at all, once the id was chosen rather than sampled.
The rule: any identifier that will be written into a schemaless text format has to be constrained so it cannot be read back as another type, at the point it is minted rather than at every point it is written -- a leading letter costs two bits and closes the whole class ([src/store/drafts.rs](../src/store/drafts.rs), #0077).
And when a flake resists reproduction under load, look for a value-dependent bug before an interleaving one: a 1-in-1000 input is indistinguishable from a rare race until you ask which inputs fail.

## `std::env::set_var` in a test fixture is a data race, and a mutex over the writers does not fix it

The test harness pointed `MAILYPOPPINS_DATA_DIR`, `TMPDIR`, `HOME` and `MAILYPOPPINS_CONFIG_DIR` at a tempdir with `set_var` and restored them on drop, serialised by a crate-wide `data_dir_lock`.
The lock made the *writers* mutually exclusive and did nothing about the readers: every `tempfile::tempdir()` on another test thread calls `getenv("TMPDIR")` without it, and glibc's `setenv` can reallocate `environ` underneath that read.
This is why Rust 2024 made `set_var` `unsafe`; it is not a tidiness point.
It also cost the suite its parallelism, because every data-dir test queued behind one mutex.
The fix is to remove the shared state rather than guard it: `config::test_env` keeps the overrides in thread-locals, and since libtest runs each test on its own thread a fixture's paths are invisible to every other test -- no lock, no serialisation, no environment mutation anywhere in the binary ([src/config.rs](../src/config.rs), #0077).
The seam has to cover *every* reader inside the binary to help, which is why `parse::materialisation_root` moved too.

## Terminal graphics are painted over the cell grid, not into it

> Superseded by #0109 (2026-09-08): the preview no longer draws images at all, so nothing in the code answers to this any more. Kept because the three consequences are properties of terminal graphics rather than of our implementation, and whoever proposes drawing pixels in a pane again will need them.

An inline image (#0010) is not cells: kitty, iTerm2 and sixel all paint pixels
the terminal owns, positioned by the cursor at the moment the escape sequence
is written, and ratatui's buffer knows nothing about them. Three consequences
shaped the implementation and will shape anything that touches it.

(1) **Clipping does not happen.** A `Paragraph` that overflows its pane is cut
at the border; an image that overflows is drawn over whatever is next to the
pane, border included. The preview therefore draws an image only when the whole
block it reserved is inside the pane (`images::fits_within`), and a
half-scrolled image simply does not appear. "Draw it and let the layout clip"
is not an option that exists.

(2) **A `TestBackend` golden cannot capture one honestly.** `ratatui-image`
smuggles the escape sequence through the buffer, so a headless golden of an
image pane would snapshot raw protocol bytes -- unreadable, and different per
protocol and per cell size. The fix is not to exclude image cells from the
snapshot but to make the headless path structurally imageless: the capability
query runs in `tui::run` alone, so no test process ever has a picker, every
`PreviewImage` carries `protocol: None`, and the golden captures the
placeholder contract instead. A golden that *could* contain an image cell is a
golden that will churn.

(3) **Halfblocks are a different feature, not a fallback.** `ratatui-image`
defaults to drawing images as coloured half-block characters when the terminal
answers nothing. That is real output in real cells -- it would change what
every non-graphics terminal shows and would land in the goldens. It was mapped
to "no graphics" deliberately; the ticket's fallback was a text placeholder.

The capability query has its own trap: it writes to stdout and reads the reply
off stdin, so it must run after the alternate screen is up and before the event
loop starts polling keys. A concurrent reader eats the reply and the terminal
looks capability-less.

## Pick the image formats the binary carries, or `image` picks all of them

`ratatui-image` exposes an `image-defaults` feature that turns on the `image`
crate's whole default format set: exr, avif (via `ravif`), y4m, tiff, plus
`rayon`. Adding it pulled ~60 crates for formats no email has ever carried.
Depending on `image` directly with `default-features = false` and
`features = ["png", "jpeg", "gif", "webp", "bmp"]` costs 16 crates instead --
cargo's feature unification then gives `ratatui-image` exactly those decoders.
Note that `cargo add` *merges* features into an existing dependency line rather
than replacing them, so removing `image-defaults` meant editing `Cargo.toml` by
hand.

## Memoising the preview body: the `Vec<Line>` was already owned

`wrap_and_style_body` was typed `fn(&'a str) -> Vec<Line<'a>>`, which read as if
the styled lines borrowed the body. They do not: every span is built from an
owned `String` (`to_string`, `format!`, `word_wrap`'s output, and
`parse_inline_markdown`'s `Vec<Span<'static>>`). The `'a` was cosmetic, so
memoising the product across frames (#0093) needed only the return type widened
to `Vec<Line<'static>>`, no ownership rework.

Two more traps for that cache. (1) Key it in O(1) or the compare is the cost you
were removing: comparing the whole body `String` every frame is itself O(body
length), so `PreviewBody` got a content `epoch` that bumps only on a real
change, and the cache keys on that epoch and the width (it also carried an
image-set element until #0109 retired inline images). The skip-draft and
primed paths refill the same text every frame, so the bump has to be gated on an
actual `(key, text)` change or the epoch churns and the cache never hits. (2)
The theme is a key too: the command palette switches it in session
(PERSO-440), and the cached lines carry its colours, so the key is
`(epoch, width, theme::revision())` and every switch moves the revision. A key
rather than an invalidation in the switch, so a later switch path cannot forget
it; anything else that keeps theme colours across frames keys on the revision
the same way. The invite memo holds the parsed event and no styles, so it needs
none.

The dirty-flag redraw (same ticket) has one non-obvious safety point: the
`watch_rx` `Disconnected` arm re-runs every iteration once it fires (the
receiver keeps yielding `Disconnected`), so marking the frame dirty there
unconditionally would spin the redraw at full speed. Guard it on an actual
`watcher_active` transition. In practice the arm is unreachable because
`run_loop` still holds the original `watch_tx`.

A single shared tokio runtime (#0095) is safe to `block_on` from many threads at
once, but only because it is multi-thread. `Runtime::block_on` takes `&self`, so
the background action threads and the two watcher threads can each drive their
own future on their own OS thread concurrently, using the one shared worker pool
and reactor. A `new_current_thread` runtime would not serve this: only one
thread can drive a current-thread scheduler at a time, so concurrent `block_on`
calls contend and spawned tasks can stall until their originating thread drives
again. The nesting panic ("Cannot start a runtime from within the context of
another runtime") never triggers here because every site runs on a plain
`std::thread::spawn` (or watcher) thread, never a tokio worker thread and never
already inside a `block_on`; `oauth2.rs` and `config_cmd/helpers.rs` guard the
genuinely nested cases themselves with `Handle::try_current()`. The runtime is a
`static LazyLock` and is never dropped: nothing relied on per-op runtime teardown
for cleanup (IMAP sockets live on async-std's global reactor and the pooled
session cache; SMTP/Graph close when their futures complete).

Two-phase startup (#0003) rests on one non-obvious detail of the store's
`INTEGRITY_CHECKED` amortisation: the expensive `PRAGMA integrity_check` (~240
ms on a 44 MB file) is what any *first* open of a store file in the process
pays, and `count_all_emails` / `outbox::counts_for_account` are ordinary read
opens that trigger it. So the win is not "skip the check" but "do the first open
off the first-paint path": move the counts read to a background thread and the
integrity check moves with it. The registry is keyed by canonical path and
counts per file, so once the background open validates a file, every later open
in that process (the active mailbox load, a sync, a mutation) trusts the verdict
and skips the walk. The corollary is a sequencing rule: the startup auto-fetch
must be queued *after* `BgResult::AccountOpened`, not up front. Two threads
opening the same never-yet-validated file concurrently both see a registry count
of 0 and both run the full check; sequencing the sync behind the open makes the
first open the only one that walks the file. The engine advisory lock (#0061) is
untouched by any of this: it is taken only by the `pending_ops` drain, never by a
read open, so which thread the open runs on is irrelevant to it. The rebuild /
salvage path (#0066) lives inside `Store::open` and simply runs on whichever
thread opened the store, foreground or background.

Mark-read on open needed no new mutation path: the `MarkAsRead` action arm and
its `set_read_flag` -> `queue_read_flag` -> `apply_set_read` route already
existed in `actions.rs`, fully wired to the durable queue, but nothing ever
dispatched the action. Both #0087 and its reversal #0110 were entirely about the
*trigger*, not the write.

#0087 put the trigger in the `run_loop` iteration: the preview always shows
`selected_email()`, so "opening a message" was the list cursor landing on a new
row, fired once per open by remembering the last message in
`App::auto_read_opened`. That premise is what made the feature wrong, and
#0110 reversed it: with a preview that follows the cursor, there is *no* cursor
move that is not an open, so a `j` / `k` walk marked a whole inbox read and owed
a `\Seen` op per row. The trigger is now the keypress that constitutes a
deliberate open, `Enter` / `e` and a focus move into the body pane, and with it
the once-per-open tracker disappeared: a trigger that fires on a keypress rather
than on every loop iteration cannot fire twice for one open.

Two placement rules survive the reversal. Firing from render is wrong:
`refresh_preview_body` runs under `&mut App` at frame top, but a store mutation
there mixes read-path and write-path concerns. And a key handler cannot open a
store, so the two focus arms in `keys.rs` push `Action::MarkAsRead` and let
`actions.rs` do the write, which is the same route the manual `u` toggle takes.
The `Enter` / `e` path is hooked on the `Action::EditCurrent` *handler*, not on
its `KeyAction`, because the handler is where it is known that the row under the
cursor is a message rather than a draft the open will decline.

*Superseded by #0111 (2026-09-08): the rich preview render is retired and the
pane is back to `wrap_and_style_body` over the plain body. What survives is the
first finding, that `html2text` was already in the tree and no external tool was
ever needed, which is why `parse::html_to_plain` still uses it and the `css`
feature stays in `Cargo.toml`. The rest is history: `render_html_body`,
`style_for_annotations` and `PreviewHtml` no longer exist. The reason for the
reversal is the last line of the paragraph, the one MIME parse per selection
change, which a one-slot memo does not amortise across navigation.*

HTML-to-text in the preview (#0091) needed no external tool and no new crate:
`html2text` was already a direct dependency, used at ingest by
`parse::html_to_plain` (`config::plain()`) to flatten HTML for the stored body.
The ticket's "evaluate w3m / lynx / pandoc" premise predated that fact. The real
defect was a double conversion (HTML flattened to plain at ingest, then
re-parsed as Markdown by `wrap_and_style_body` in `preview.rs`), not a missing
renderer. The fix uses the crate's *rich* interface: `html2text::config::rich()`
`.lines_from_read(html, width)` returns `Vec<TaggedLine<Vec<RichAnnotation>>>`
already wrapped to a width, with per-span annotations (`Strong`, `Emphasis`,
`Link`, `Code`, CSS `Colour`) that map one-to-one onto ratatui `Style` in
`style_for_annotations`. The "outer" annotation comes first in the Vec, so
folding left-to-right layers inner over outer (a `<strong>` inside a link keeps
the underline and adds bold). `config::rich()` defaults `include_link_footnotes`
to false, so links render as their visible text (no `[1]` markers); the `b`/`tb`
browser hatch stays the full-fidelity path. Sourcing the HTML at preview time
reuses `store::read::load_html`, which parses the raw RFC822 on the IMAP path
(no `html` blob there, unlike Graph), so it costs one MIME parse per selection
change; it is memoised in `PreviewHtml` (paid on cursor moves, never per frame).
A per-row `has_html` flag would let it skip plain-only mail the way the
inline-image refresh skips attachment-less rows.

An HTML signature converted to Markdown must use Markdown *hard* breaks or its
line structure collapses in the sent HTML (#0103). `parse::html_to_markdown`
turns `<br>` into `  \n` (two trailing spaces, a CommonMark hard break), not a
plain `\n`: pulldown-cmark treats a lone newline inside a paragraph as a soft
break and renders it as a single space, so `Name<br>Title<br>...` would come out
as one run-on line in the `text/html` part. The two trailing spaces are
invisible in the `text/plain` part, so the same converted Markdown serves both.
Related: many clients (Gmail, Outlook) strip a `<head><style>` block, so the
outgoing wrapper sets `font-family`/`font-size` both there and as an inline
`style` on a top-level content `<div>`; without the inline copy the body falls
back to the client default while any inline-styled fragment (a pasted quote)
keeps its own size, which is what made the signature look larger than the body.
The signature is Markdown end to end now: `config::resolve_signature_markdown`
is the single conversion point (`looks_like_html` sniff, then convert), so the
send path never injects pre-styled signature HTML and can no longer double it.

## Overlay-covered status lines (2026-08-20, #0104)

`App::set_status_level` writes to the bottom status bar, but every modal
overlay (`render_overlays`) clears and repaints the whole frame, so a status
set while an overlay is open is invisible until the overlay closes. This is
why the search overlay's declined actions looked like "nothing happened":
the decline text went to a bar the overlay was covering. An overlay that
declines or reports must speak through its own chrome (the search overlay
uses `server_search_status`, rendered in its footer line); reserve
`set_status_level` for results the user sees after the overlay is gone
(editor round trips, drafts, sends).

## The browser rendition lost its cid rewrite in the store rebuild (2026-08-25)

The pre-#0037 build wrote a `.html` beside every received `.md` and
`rewrite_cid_references` replaced `cid:` URLs with `file://` paths at save
time (see the CSP entry above). The #0037 store-only ingest deleted that
whole path, and the on-demand browser rendition (`html_rendition_for_row`)
wrote the html blob verbatim -- so inline images silently regressed to broken
icons in the browser while the TUI preview, which decoded `cid:` parts itself
back then, kept working (that preview path is gone since #0109; only the
browser rendition decodes `cid:` now). The rendition now inlines each
referenced image part
as a `data:` URI (`parse::embed_inline_images`), which needs no extracted
files and keeps the page self-contained. When a legacy path is nuked, grep
the lessons in this file for behaviours it carried: the charset meta and CSP
injection described above went down with the same deletion and were restored
into `html_temp_file` a commit later. The restored CSP says `img-src data:`
rather than the old `data: cid: file:`: nothing rewrites to `file://` paths
anymore, and a surviving `cid:` URL is unloadable in a browser regardless of
policy. Remote images stay blocked by default, so a newsletter with
http(s)-hosted images shows placeholders in the browser rendition unless
`[reader] remote_images` lets its `https:` images load (PERSO-352); that is
the tracking-pixel stance, not a regression.

## HTML comment sentinels pass straight through pulldown-cmark (2026-08-30)

#0106 Part 2 wraps a draft's spliced signature block in
`<!-- mp:sig-start -->` / `<!-- mp:sig-end -->` comment lines so a re-splice can
find it. CommonMark treats a comment on its own line as a raw HTML block and
`pulldown-cmark` emits it verbatim, so the sentinels would otherwise land in the
sent HTML part. The fix is to strip the sentinel lines from the Markdown
*before* conversion (`draft::strip_signature_sentinels`), on both the HTML path
(`markdown_to_html`) and the plain path (`plain_text_body`), plus the TUI
preview. Stripping the resulting `<!-- ... -->` from `html_output` would also
work, but stripping the source lines keeps the signature content and its
surrounding blank lines intact in one place for every consumer. An `EditDraft`
re-splice only rewrites the body when the wizard's `signature_name` actually
changed from `signature_initial`, so a plain recipient edit never disturbs the
block (and never spuriously adds one to a legacy draft that has no sentinels).

## Flattening a per-account namespace needs a collision rule (2026-09-07)

#0107 moved signatures from `[accounts.<acct>.signatures.<name>]`, a namespace
keyed by account *and* name, to one flat directory keyed by name alone. The
first migration walked every account and wrote `signatures/<name>.md`, so two
accounts that each defined `default` with different content collapsed into the
first account's file: the second was `continue`d as "already exists" while its
recorded default still said `default`, and it signed mail with the other
identity. The rule now is per-run claim tracking (`migration_target_name` in
`src/signatures.rs`): the first account to claim a name gets it, a second one
with byte-identical content shares the file, and anything else lands under
`<account>-<name>` with that account's default pointed at it. Claiming happens
even when nothing is written, which is what keeps a rerun deterministic: it
re-derives the same target, finds the file there and leaves it alone, so a
hand-edited file is never clobbered and no second copy appears. Whenever a
narrower key becomes a wider one, write the collision case down before the
happy path.

## A migration notice must not overclaim what it copied (2026-09-07)

The same migration printed "the tables can be deleted; your signatures were
copied out of them" unconditionally, while per-entry failures (an unusable
name, a `path` that no longer reads) went to `log::warn!`, which `init_logging`
routes to a log file rather than stderr. `mp config init` then rewrites
`config.toml` without those tables, so the user could be told to delete the
only surviving copy. `run_config_signature_migration` now returns the skipped
entries and `dead_signature_tables_notice` names each account and entry and
drops the "can be deleted" phrasing while any remain. Splitting the notice into
a pure function that returns a `String` is also what makes it testable: nothing
in the test suite captures stderr.

## In-place file edits break "did the selection change" guards (2026-09-07)

The `EditDraft` re-splice guard described above (`signature_name !=
signature_initial`) was correct only while a wizard edit produced a new value to
compare. #0107 made `e` on the Signature field edit `signatures/<name>.md` in
place, so the name stays identical, the guard stays false, and the draft kept
the pre-edit block while the status line claimed the signature was updated. The
wizard now carries a `signature_edited` flag that `edit_compose_signature` sets
on a successful `$EDITOR` return, and `ComposeWizard::signature_needs_respice`
ORs it into the comparison. Any guard phrased as "the identifier changed" needs
revisiting the moment the thing it identifies becomes mutable in place.

## A key-event drain has to be incremental, not a bulk read (2026-09-08)

Coalescing crossterm events before a paint (#0108) looks like a job for "read
everything the queue has, apply it all, draw once". It is not, because some
keys end in `$EDITOR`. Whether a key yields a terminal-suspending action is a
property of `App::pending_actions` *after* `app.update` ran, and depends on
`pending_prefix`, focus, the active overlay and each action's own guards, so it
cannot be decided from the raw `KeyEvent`. Worse, the mistake is not
recoverable: once an event has left the kernel tty buffer there is no way to
push it back, and `suspend_terminal` only leaves the alternate screen while
`edit_file` spawns the editor with inherited stdin. A bulk drain that noticed
the suspending action afterwards would already have eaten the keystrokes the
editor is owed. The loop therefore polls with a zero timeout, reads exactly one
event, runs `app.update`, and re-checks the queue, breaking the moment a
suspending action appears. The same drain is bounded by a batch cap and a
50 ms budget so a paste or a stuck key cannot starve the paint.

## A fallback lookup that repairs one case silently swallows its neighbour (2026-09-09)

Ingest's `message_id` fallback (#0112) was written for a UIDVALIDITY reset and
its doc comment said so, but nothing enforced it, so it also fired whenever a
mailbox held two server-side copies of one message. Both copies landed on one
row whose UID flipped to whichever was ingested last, the other copy stayed out
of the skip list, and the fetch re-downloaded it forever. Every log line read
as success: `16 new, 84 already ingested`, spans committing, blobs deduping.
The tell was arithmetic, not an error: sum `copies - 1` over the mailbox and it
equals the stable "new" count exactly. When a lookup exists to repair one
narrow situation, the caller has to state that the situation holds; a doc
comment naming it is not a guard.

## Gating a `LIMIT 1` lookup after the fact invents a phantom row

The obvious way to fix the above is to keep the `ORDER BY id LIMIT 1` candidate
query and reject its answer when it is ineligible. That is wrong once the fix
lands, and only looks right before it: at most one row per
`(mailbox, message_id)` exists today *because* the unconditional rebind
collapses them, so the moment several rows can coexist, `LIMIT 1` returns an
arbitrary one and keeps returning it. Two rows parked on the `-id` move
sentinel under one Message-ID is the concrete break: the first ingest rebinds
row 1, the second still picks row 1, now ineligible, so it inserts a third row
and strands row 2 on a negative UID that nothing prunes (`vanished_uids` skips
`uid > 0` only) and nothing rebinds again. Eligibility has to be part of
candidate *selection*. Reading every candidate in preference order and taking
the first eligible one is the version that stays correct, and it beats a SQL
`NOT IN` here because the ineligible set is the server's whole UID listing,
thousands of values, while the candidate set is one row per copy.

## A test helper's default decides which branch the whole suite exercises

`MailboxFetch` gained a `listed` field for the #0112 gate, and the engine tests'
`fetch()` helper could have defaulted it to an empty vec. An empty listing is
the gate's degradation path, so that default would have quietly sent every
existing engine test down the unconditional rebind and left the gate itself
untested while the suite stayed green. The helper derives `listed` from the
UIDs each test scripts, and the degradation gets its own test that clears the
field on purpose. When a new field has a "cannot answer" value, a test helper
must not pick it by default.

## An idle-looking async entry point is re-entrant as soon as two of its callers exist

`outbox::drain` reads its rows once, works through them one network round trip
at a time, and was called by every send as well as by the sync tick. Nothing in
its shape says "one at a time", and nothing enforced it, so six sends in six
seconds ran six overlapping drains and each one appended the rows the others had
not finished yet: 6, 5, 4, 3, 2 and 1 copies of six messages on the server
(#0116). The mutation queue next door had taken the per-account advisory lock for
this exact reason since #0061, and the outbox simply never did. A durable queue
whose drain is not serialised has a duplicate-work bug waiting for the first slow
item; here it was a 19.7 MB message taking 5.8 seconds.

## `flock` beats a lease when the work item can be arbitrarily slow

The alternative to a per-account lock was a per-row claim with a timeout, which
is the usual shape for a durable queue with no daemon behind it. It does not
survive this workload. The lease has to outlast the slowest APPEND or a live
attempt is reclaimed under itself, and the reclaiming drain cannot distinguish
"the copy is not on the server" from "the copy is still being uploaded", so it
appends and the duplicate is back. `flock` needs no lease because the kernel
already knows whether the holder is alive, and it releases on `close(2)` however
the holder went away. Reach for a lease only when the lock cannot be held for the
duration of the work.

## Count the attempt before the request, not after the answer

`outbox.attempts` counted APPENDs that had come back failed, and the dedup search
was gated on it, so a first attempt never searched. That gate is right on the
common path (the Message-ID is minted per build, so nothing can be there yet) and
wrong everywhere else: a process killed inside its APPEND left `attempts = 0`, so
the next drain could not tell it from a row nobody had ever touched and appended
a second copy of a message the server already held. Committing the increment
immediately before the request, exactly as `submission_started_at` is committed
before the SMTP session, makes the ambiguity durable at the cost of one UPDATE.
The gate keeps its cheapness by reading the counter as it stood before the
increment.

## A concurrency test that passes against the broken code proves nothing

The race here only reproduces if the second drain starts while the first is
*inside* its APPEND, which no amount of `tokio::join!` guarantees on its own. The
fake Sent mailbox has to park the first APPEND on a `Notify` and let the racing
drain run to completion before releasing it, and the ledger of appended copies
has to be shared by both sessions, since a per-session fake cannot answer "how
many copies does this account have". Both new tests were run against the
unguarded code before being run against the fixed code: the race test reports two
copies of the first message, and the kill test reports zero dedup searches on the
reclaim.

## A membership guard is only observable when the two sets overlap

The #0112 seeding guard, which empties the rebind gate on a UIDVALIDITY reset or
a short enumeration, was covered by tests that passed with either half of it
deleted. Both fixtures renumbered onto UIDs the store did not hold (11 and 12
over rows on 6540 and 6542, or a listing of `[6542]` against a candidate row on
6540), so `listed.contains(candidate_uid)` was false either way and the branch
never changed an outcome. A test that pins a set-membership test has to put the
stored value *inside* the set: here a listing of `[10, 11]` over rows parked on
11 and 12, which is also the realistic reset, a recreated mailbox restarting its
numbering low over a store that still holds those numbers. Assert on the row ids
as well as the UIDs, since the broken path reaches the same UID list by inserting
a new row and overwriting another through the identity lookup.

## A per-pass degradation dies with the pass that earned it

The #0112 rebind gate degrades on a UIDVALIDITY reset, which is right, and the
degradation lasted exactly one pass, which is not: `record_mailbox_cursor`
writes the new UIDVALIDITY at the end of the detecting pass, so `known.resolve`
reports no reset from the next pass onward, while that pass had refetched only
its window (100 UIDs on a TUI tick, 50 on `mp sync`). Every row below the window
went into the next pass carrying a number from a numbering that no longer
existed, and met the gate the reset was supposed to switch off (#0117). Whenever
a condition switches behaviour off for "the pass that noticed", check what the
noticing pass covered: if it can be a window rather than the whole thing, the
switch is off again while the work is still half done.

## A stale UID is not a duplicate row, it is a message that cannot arrive

The #0117 straggler looks like a cosmetic duplicate and is not. `known_uids` is
`SELECT uid FROM messages`, so a row parked on a recycled UID puts that UID in
the skip list and pass 2 of the fetch never asks for it; the server still lists
the UID, so `vanished_uids` never prunes the row either. The message the server
actually holds there is then undownloadable for good, `apply_flags` keeps
applying its flags to the wrong row, and no pass converges it, `mp sync` and a
full TUI sync alike, because the window is not what is wrong. Any store keyed on
a server-assigned number needs the same question asked of it: what happens when
a row's claim to a number outlives the numbering, and is there a path that
notices.

The fix frees the number, which is not the same as asking for it. The download
window is positional (`listed.iter().rev().take(n)`), so it is the top of the
mailbox and the freed numbers are below it: the message arrives on the next
*full* sync, not the next tick. That is still the whole point, because before it
the full sync was blocked too, but a fix that unblocks a path is worth stating
as the path it unblocks rather than as "it converges now".

## Unbind after the ingest loop, not before it

The fix takes every row still sitting on a listed UID the reset pass did not
ingest off that UID. Doing it before the loop is tempting, and it also repairs
the older hazard where a recycled UID inside the pass's own window overwrites the
row parked on it through the identity lookup. It cannot be done there: with every
row already off its listed UID, the #0112 seeding guard has nothing left to
decline, its reset half becomes dead code, and the two tests that pin that half
pass with it deleted. A fix that makes an existing guard unobservable has removed
the guard, whatever the diff says. Run the guard's own tests against each half
deleted before and after, and if a half stops biting, the fix is in the wrong
place.

## A timestamp captured before a loop cannot see what the loop is for

#0116's guarded drain sweeps again while the last pass completed something, so
the lock holder files the row its refused peer left behind rather than leaving
it for the next tick. It captured `now` once, in `send::drain_account` before
the lock was taken, and handed that same value to all four sweeps. `drain`
skips a row whose `updated + backoff_secs(attempts) > now`, and a fresh row has
`attempts = 0` and so no backoff, which reduces the test to `updated > now`.
The row a re-sweep exists to pick up is stamped by `record_submission` while
the holder is inside its APPEND, after the holder read the clock, so every
re-sweep skipped exactly the row it was added for and the loop broke on
`pass.completed == 0`. The primary lock worked, the tests passed, and the
secondary mechanism was dead for two commits. When a loop re-reads state to
catch work that arrived after it started, re-read the clock it filters that
state with too; `now.max(unix_now())` keeps an injected timestamp authoritative
without freezing time.

## A test that holds on a wall-clock margin is a flake with a fuse

The race test made its rows eligible by draining at `unix_now() + 5`, with a
comment saying it kept them out of a backoff they were never in. The margin also
put the peer's `updated` five seconds *behind* the holder's `now`, which the
live path cannot produce, and that is what hid the inert sweep: `holder
.completed == 2` certified a timeline production never runs. It was the test's
only nondeterminism as well. Five seconds of real time is a budget, and a loaded
run spends it: under 48 concurrent copies of the test binary at 16 threads, one
of the five seconds was consumed in 10% of runs, and a long enough stall between
the capture and the peer's commit inverts the assertion. Backdating the holder's
`now` instead costs nothing and removes the budget: the peer's row is stamped
after it, as in production, and the drain's own clock read strictly follows that
stamp, so no stall can flip it.

## A deadline goes between commands, never inside one

#0113 bounds the IMAP body fetch so a slow mailbox yields the tick. The obvious
implementation, `tokio::time::timeout` around the `UID FETCH`, is the one that
cannot be used: the session is pooled (`imap_client::pool`), and dropping a
command's response stream mid-stream leaves unread bytes on the connection, so
the next borrower reads this fetch's mail as the answer to its own command. The
pool already knows this, which is why a borrower whose op failed poisons the
session rather than returning it, and a cancelled timeout does not look like a
failure to anyone.

So the fetch is cut into chunks of 20 UIDs and the clock is read *between* them:
a chunk that has been asked for is always collected in full, and the pass stops
at a boundary where the session is idle and clean. The same shape is why the
first chunk always goes out even on a deadline that has already expired: a pass
that can stop before doing anything is a pass that can make no progress, and a
mailbox whose fetch starts late would then never converge.

The rule generalises to every long IMAP or SMTP command in this codebase.
Bounding one means splitting it into commands you can afford to finish, not
interrupting the one you are in.

## An oracle binary is built with `--locked`, or it is not the same binary

Plain `cargo install --path .` re-resolves the dependency graph and is free to walk past `Cargo.lock`, so the installed `mp` can differ from the one `cargo test` builds.
Capturing the pre-daemon baselines (#0118) hit it: a clap newer than the pinned 4.5.54 renders an empty-string default as `[default: ""]` where 4.5.54 renders `[default: ]`, one line of `mp search --help`, and that single line put the captured `docs/baselines/pre-daemon/cli-help.txt` at odds with `tests/snapshots/cli_help_snapshot__cli_help_surface_snapshot.snap`.
A baseline, an oracle, or anything else whose whole job is to be compared against the test suite is installed with `cargo install --path . --locked`.
The difference is invisible until the diff appears, and then it looks like a regression in whatever is being measured.

## `/tmp` is tmpfs on this host, so a cold-cache benchmark taken there measures nothing

The P0-U6 fixture (`examples/mkfixture.rs`) writes its store under `/tmp` by default, and on this machine `/tmp` is a tmpfs: the files never reach a disk, so every figure in `docs/baselines/pre-daemon/measurements.md` is a lower bound against a real data directory and none of them says anything about cold-cache behaviour.
Dropping the page cache there changes nothing, because there is no page cache to drop.
A cold figure needs a data directory on a real filesystem and root for `sysctl -w vm.drop_caches=3`, and until both exist the row stays `NOT TAKEN` rather than being filled with the tmpfs number.

## A serialized section that can call back into itself needs a reentrant gate, not a `Mutex`

The P1a-U6 bootstrap prototype (#0119) runs its ten-step sequence under one gate, and its race tests fire a hook at each boundary that calls `mutate` on the bootstrapping thread, which is what makes them deterministic with no threads, no barriers and no sleeps.
A plain `std::sync::Mutex` held across those hooks deadlocks on itself, so the gate records the thread that owns it and lets a reentrant caller through while another thread blocks.
The constraint is not a test artifact: any callback the real hub invokes while holding the bootstrap gate (an event hook, a metric, a log sink that reads state) re-enters it the same way.

## `cargo fmt -- <file>` formats the whole workspace

`cargo fmt -- tests/some_file.rs` ignores the path: it formats every target in the workspace, which in P2-U4, when the tree was not rustfmt-clean, turned a one-file addition into 89 modified files across `src/`, `tests/` and `examples/`.
The tree has been rustfmt-clean since PERSO-222 and CI runs `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings`, so plain `cargo fmt --all` is the way to format a change; a diff in a file the change never touched means the toolchain's rustfmt is not CI's stable one.

## One help snapshot cannot describe two feature configurations

`tests/cli_help_snapshot.rs` is not feature-gated, so it runs under both `cargo test --workspace` and `cargo test --workspace --features daemon` against the single file `tests/snapshots/cli_help_snapshot__cli_help_surface_snapshot.snap`.
A subcommand that exists only under `--features daemon` therefore makes one of the two runs fail whatever the snapshot holds, which is why P2-U7 landed `mp daemon` with `#[command(hide = true)]`: a hidden command is absent from the `Commands:` block the snapshot walks, so both builds render byte-identical help and the snapshot never moved.
P4-U1 drops the `cfg` and the `hide` together and moves the snapshot once, with the website command pages in the same commit.

## The daemon start lock is held by whoever waits for readiness, not by whoever binds

`mp daemon start` must hold `daemon.start.lock` across the spawn *and* the readiness wait, because releasing it at spawn time lets a second starter probe a socket the first daemon has not bound yet and spawn a second daemon.
The child it spawns therefore cannot take the same lock (`flock` is per open file description and the child's fd is closed by `CLOEXEC`), so `start` passes `MAILYPOPPINS_DAEMON_START_LOCK_HELD=1` and the child skips the acquisition; a hand-typed `mp daemon run` takes the lock itself and drops it once the socket is bound and the runtime files are written.
Readiness is a real `daemon.status` round trip rather than the socket file existing, because the inode appears before `accept` does.

## A wire shape that carries only a derived date cannot render the CLI listing

`message.list` (P2-U11) carried `date_sort`, the UTC sort key `tui::app::resolve_date` derives, while `read_cmd::render_list` prints `messages.date_display`, the `Date:` header verbatim with the sender's offset.
The derivation is lossy, so `mp --daemon list-messages` could not reproduce `mp list-messages` byte for byte from the wire alone, and it filled that one column from the local store while taking everything else printed (which messages, in which order, how many the mailbox holds) from the daemon.

Resolved in the P2-U12 review pass: the row carries `date_display` beside `date_sort` and the routed path opens no store at all.
The lesson outlives the workaround: any shape a client renders has to carry the display form of a field beside the sortable one, or own the rendering itself.

## A dispatcher owned by the state its methods read would be a cycle

P3a-U2 put the `Dispatcher` inside `DaemonState`, which is the natural home: connections already share an `Arc<DaemonState>`, and the handshake derives its capability list from `state.dispatcher.specs()`.
The trap is the other direction. `Method::call` receives no state, so a re-homed `account.list` that still wanted `&DaemonState` would need every registered method to hold an `Arc<DaemonState>` that owns the dispatcher that owns the method: a reference cycle that never drops, built at startup.

The fix is to hand a method only what it reads, not the state it lives in.
Both Phase 2 methods read one thing, the configured accounts, so `DaemonState::configured` became an `Arc<Vec<AccountConfig>>` and each method holds a clone of that `Arc`.
`methods::{account,message}::list` take `&[AccountConfig]` instead of `&DaemonState`, which also makes them callable from a test with no daemon at all.
When Phase 5 adds account runtimes, the same rule applies: hand the method a handle to the runtime, never the state that owns the table of them.

## A borrowed reader that drops notifications cannot be given events later

`mp_client::Connection` reads with a borrowed reader and sequential calls, and until P3a-U4 `call` classified a server-initiated notification as `Ignorable` and dropped it.
That is invisible while nothing is subscribed and lossy the moment a connection bootstraps: an event committed while a call is in flight arrives on the same socket as the reply, and dropping it opens a revision gap the client can only exit by bootstrapping again.
Buffering the frame instead costs one `VecDeque`, and `next_notification` hands buffered frames over before it reads: no owned reader task, no receiver, and the "one borrowed reader, calls are sequential" design stays intact.

The daemon side has the mirror rule: a connection's queued events are written **between** requests, never inside one, because a response frame and an event frame may not interleave on the wire.

## A `Notify` selected against a socket read must re-check before it waits

The daemon's per-connection writer is a `tokio::select!` over `reader.read` and the connection's event queue, and `select!` drops whichever future did not win.
A queue wake-up implemented as a bare `notified().await` loses every `notify_waiters` that fires while the read arm is being polled, and the events sit in the queue until the *next* unrelated frame arrives.
The fix is the register-then-check pattern `CancelToken::cancelled` already uses: create the `notified()` future, check the queue, and only then await.
A push that races the check has already registered, and one that lands before it is seen by the check.

## A stalled reader is bounded by draining eagerly, not by writing less

P3a-U6 had to keep one client that never reads from growing the daemon's memory or delaying anybody else.
The instinct is to slow the producer down; the answer is the opposite.
`CanonicalState::apply` pushes into an unbounded per-connection `EventQueue` under the state lock, so the connection task drains that queue into its bounded `Outbound` on every wake-up, whether or not the socket will take a byte.
The `Outbound` coalesces, then overflows, then poisons itself and asks for a re-bootstrap; the unbounded queue behind it never holds more than one hand-off.

That only works because the write arm cannot starve the drain arm.
`AsyncWriteExt::write` is cancellation-safe and returns how much the kernel took, so the loop keeps a partially written frame plus an offset and re-offers the remainder next time round; `write_all` in a `select!` arm would lose a partial write.
A blocked write is then simply a pending arm, and the drain and the reader keep running beside it.

## A lifecycle event needs its own queue when the change queue is a pinned shape

Operation progress and finished events are `Event::Lifecycle`, they take a state revision, and they reach every bootstrapped connection: the fan-out `CanonicalState::apply` already runs.
What blocks reusing it is the shape of the queue, not the fan-out: `EventQueue::{try_recv,drain}` hand back `(Revision, Change)` and `tests/daemon_bootstrap.rs` pins that pair, so a `Change::Lifecycle` variant would have to answer `Change::account()` and be reducible into the state, which is exactly what a lifecycle event is not.

Each endpoint therefore carries a second `VecDeque<(Revision, Event)>` that `CanonicalState::publish` writes and `EventQueue::drain_lifecycle` empties, sharing the endpoint's one `Notify` and its `attached` flag, so "only a bootstrapped connection is a subscriber" holds for both without a second rule.
The connection loop merges the two drains by revision before offering them to `Outbound`, because `push` is documented to be offered its items in non-decreasing revision order and two independently drained queues are not.
Merging is necessary and not sufficient: the merge has to happen under both locks at once, which is the lesson below.

## An operation registry stamps no revision, and its fan-out runs synchronously

The registry emits events and never numbers them: revisions belong to the canonical state, and an operation that took one per progress report would burn thousands.
It queues them for `drain_events` and calls a fan-out installed once at startup, which drains and publishes each one at the next canonical revision.

Synchronous, on the thread that emitted, is what makes `operation.cancel` an honest `Command`: by the time `OperationRegistry::cancel` returns, the finished event is published, so `CanonicalState::revision()` is the number that event travelled at.
A publisher task draining in the background would make the outcome's revision a guess below the event's.
The lock discipline that allows it is that every mutation collects its events under the registry lock, releases it, and only then calls the fan-out, so nothing the canonical state does can re-enter the operation table.

## Two contract tests can pin two rules that contradict each other

P3a-U3 pinned a client tracker that treats any revision above `watermark + 1` as a gap; P3a-U5 pinned coalescing, where a merged entry takes the newer revision and the older number never travels.
Both suites are green, because Phase 3a commits no change of its own and the burst hook names distinct resources on purpose, so nothing coalesces on a stream any test watches.
The contradiction only shows when the two documents are read side by side, which is what the phase exit sweep is for: a unit-by-unit review sees one rule at a time and each one is correct alone.

The general form: a contract split across units needs a reader at the end whose job is the seams, not the units.
Cross-check the invariants a later unit weakened against the ones an earlier unit pinned, and when they disagree, write down which one the wire actually guarantees rather than quietly picking the stricter one.

## Draining two queues under two locks reorders what the merge then cannot fix

The connection loop merged the domain and lifecycle queues by revision, but it took each queue's lock in turn: `drain()`, then `drain_lifecycle()`.
Between the two acquisitions a change can commit at revision N and a lifecycle event publish at N+1, and only the second one is in that drain.
The client is then offered N+1 and, on the next round, N, which sits at or below its watermark, so `StateTracker` drops it as a duplicate and the change is lost for good: no snapshot brings it back and no resync is asked for.

Sorting after the fact cannot help, because the two drains never saw the same instant.
`EventQueue::drain_all` takes both locks before it empties either, which makes the pair atomic against a fan-out that takes one lock at a time, and `Outbound::push` now debug-asserts that the revisions it is offered are non-decreasing, so a future caller that reintroduces the split fails in the test suite instead of on a socket.
The lock order is fixed (events, then lifecycle) and nothing takes them the other way round, which is what keeps the two-lock hold deadlock-free.

## A subscription that a teardown path has to remember is a subscription that leaks

`CanonicalState::subscribe` handed back a queue and left `unsubscribe` to the caller, so every way a connection can end - a clean close, a framing error, a panic in the task - was a path that had to remember to call it, and none of them was tested.
Making the queue own its registration (an `Arc<Subscription>` inside `EventQueue` whose `Drop` removes the endpoint) keeps the pinned `subscribe(&self, conn) -> EventQueue` signature the contract tests use and makes the removal unforgettable.

The ordering that used to be a comment is now a `drop`: the connection task keeps its own handle past `serve_connection` so the cancellations a disconnect publishes still fan out while it is a subscriber, and the endpoint goes when that handle does.
`Weak` rather than `Arc` to the state's `Inner`, so the queue cannot keep the whole state alive, and a state that is already gone has no map to clean up.

## `flock` refuses a second acquire from the same process, so a lock test needs no spawned holder

`flock(2)` is scoped to the open file description, not to the process: opening `store.lock` twice in one process gives two descriptions, and the second `LOCK_EX | LOCK_NB` is refused with `EWOULDBLOCK` exactly as it would be from another process (`fcntl(2)` locks are the opposite, which is where the intuition comes from). A test for the engine lock (#0061, extended to the sync ingest in #0122) therefore holds it with a plain `EngineLock::try_acquire_at` on the test thread and drives the guarded call right after; `tests/engine_lock_ingest.rs` is nine tests and one spawned process, and that one is spawned to pin `mp sync`'s stdout and exit code rather than to hold anything.

## An unresolved import hides every other error in a contract test

`rustc` reports `E0432` for the module a T unit invents, then suppresses the errors that would come from using it, so a contract test can be full of type errors, wrong bounds and misplaced `.await`s and still produce the clean two-line failure the T unit quotes as proof.
The implementer discovers them one at a time, in a file they are not allowed to edit.

Type-check the test against a throwaway stub before committing it: a scratch crate in `/tmp` with a `path` dependency on this one, the pinned API as `todo!()` bodies with the real field types (so `Send`/`Sync` bounds are exercised for real), and a copy of the test whose two `use` lines point at the stub.
`cargo test --no-run` there proves the body compiles; the repository still sees only the `E0432` pair.

## The store's futures are not `Send`, so a boxed hook has to leave the runtime

`futures::future::BoxFuture` is `Send`, and every path that touches a `Store` produces a future that is not: `run_sync`, `send::resume_outbox` and `pending_ops::resume_account` all hold a `&Store` across an `await`, `rusqlite::Connection` is not `Sync`, so `&Store` is not `Send`.
Nothing about the account runtime's `TickHooks` (three boxed async callbacks, P3b-U4) is negotiable there: the seam has to be boxed because `SyncBackend` returns `impl Future` and is not object safe, and a boxed future has to be `Send`.

The production hooks therefore run their `!Send` future on a plain `std::thread` that `block_on`s a shared runtime, and await a `oneshot` for the result, which is the same shape the TUI's background actions already use (`src/tui/runtime.rs`, #0095).
`block_on` from a plain thread and never from a tokio worker is what keeps it from nesting one runtime inside another; one lazily-built shared runtime rather than one per call is what keeps it from spawning a worker per core on every tick.

## A runtime that holds the engine lock must not call the guarded entry point

`run_sync_guarded_at` takes `<account_dir>/store.lock` for the length of the call, which is right for `mp sync` and the TUI, and wrong inside an `AccountRuntime`: the runtime already holds that lock for its whole lifetime, `flock` is per open file description, and the guard would open a second description of the same file, contend with its own holder and return `Ok(None)` on every tick the daemon ever ran.
A daemon whose sync body silently does nothing is not a failure any test would have caught, because the refusal is a documented success.

The rule is that the guard belongs to whoever does not already hold the lock.
Inside the runtime the body calls `run_sync` directly, under a lock held for longer than the call, which is strictly stronger than what the guard provides.

## Adding a `Change` variant recompiles every earlier contract test that matched on it

`src/daemon/state/snapshot.rs`'s `Change` is a plain enum, and `tests/daemon_bootstrap.rs` (P3a-U3) reduces a snapshot with an exhaustive `match change { … }` and no wildcard arm.
That was the right way to write it: the reducer is deliberately the test's own code rather than the daemon's, so a new kind of change must be a compile error somebody looks at instead of a silently ignored arm.
The price is that every later unit adding a variant breaks a test file it is not allowed to edit, and the break is a `E0004` in a *different* T unit's file than the one it is implementing.

The variant is still the right shape, so the fix is a one-arm edit to the older file, and the unit that adds a variant should budget for it and get it approved rather than discover it at validation time.
A `#[non_exhaustive]` enum would not help: it forces a wildcard on downstream crates, and a file that has none stops compiling either way.

## A derived `Default` and a serde field default are two different configurations

`SmtpSettings` and `ImapSettings` carried `#[serde(default = "default_smtp_port")]` on `port` *and* `#[derive(Default)]` on the struct.
The two disagree by construction: a `config.toml` with an empty `[accounts.smtp]` table loads port 465, and one with no `[accounts.smtp]` table at all loads port 0, because the absent table takes `AccountConfig`'s `#[serde(default)]`, which is the derived `Default`, and the field defaults never run.
The same omission gave `fetch_concurrency = 0` and `body_fetch_deadline_secs = 0`, so an account configured without an `[accounts.imap]` table asked for an unbounded body fetch it never meant.
`EmailSettings` was already right, with a hand-written `Default` that calls the same functions its `serde(default = …)` attributes name.

Nothing noticed for as long as the values were only ever read after a connection attempt failed. `config.get` reporting the *effective* configuration (P3b-U8) is what made the two readings visible in one place.
When a struct has per-field serde defaults and is itself the target of a `#[serde(default)]`, write `Default` by hand from the same functions.

## `rustfmt <file>` formats the whole module tree below it

`rustfmt --edition 2021 src/daemon/mod.rs` does not format that file: it formats it *and* every `mod` it declares, recursively, because rustfmt takes a crate root and follows the module graph.
Running it on a `mod.rs` to tidy a two-line edit reformatted `src/daemon/runtime/mod.rs`, a file the unit never touched, and put unrelated churn in the diff.

Format the leaf files you edited, and check `git diff --stat` afterwards for files you did not.

## A `fork` in a test binary keeps its siblings' `flock`s alive, and that is a flake

Roughly one run in twelve of the whole binary fails in `the_unconditional_policy_still_rebinds_onto_a_listed_uid_under_the_lock` or `the_lock_holder_runs_the_pass_and_releases_the_lock`, with a guarded pass returning `Ok(None)` (the "another engine holds the lock" refusal) against a lock file in its own tempdir that nothing else should be able to hold.
`mp_sync_exits_zero_and_says_it_skipped_when_another_process_holds_the_lock` runs in the same binary and `fork`s an `mp` child while other tests hold their own `flock`'d descriptors: the child inherits every open descriptor until `exec` closes the `O_CLOEXEC` ones, and an inherited copy keeps the `flock` alive for that window.

Measured at 2 failures in 25 runs on the tree with the config-ownership unit and 2 in 25 on the tree without it, so it was not that unit's doing.

The fix is a test target of its own: `tests/engine_lock_ingest_cli.rs` holds that one test and nothing else, so the fork has no sibling thread whose descriptors it can duplicate.
It is declared in `Cargo.toml` with no `required-features`, because it is default-suite behaviour and only the binary boundary changed.
Twenty runs of `engine_lock_ingest` and ten of `engine_lock_ingest_cli` pass after the split.

The general rule: a test that spawns a process and a test that holds an `flock` must not share a binary, and widening an assertion is never the answer to either.

## A debounce that re-records its timer on every poll never fires

The first `DraftWatcher::poll_once` marked a moving file pending and stamped it with `now`; every later poll that found the same observation fell through to the same "mark it pending" arm and stamped it again.
Every in-process test still passed, because they drive the clock by hand and poll exactly one debounce apart, which is the one spacing where a timer that restarts on every poll still elapses.
The daemon polls far more often than it debounces (25 ms against 100 ms in the sandbox, 1000 against 300 in production), so over the socket nothing ever settled and twelve tests waited 20 seconds each for an event that could not arrive.

A debounce has three arms, not two: the observation moved (restart the window), it held still and the window has not elapsed (do nothing at all), it held still and the window has elapsed (settle).
Any test that only ever polls at the debounce interval cannot tell the middle arm from the first.

## `gray_matter` reports a YAML scan failure as a null document, with no position

`gray_matter`'s YAML engine is `YamlLoader::load_from_str(...).unwrap_or(Pod::Null)`, so a frontmatter block that does not scan reaches `parse_email_draft` as a null document and fails at the *deserialize* step with no line, no column and no mention of the syntax.
The position exists, it is just thrown away one layer down.

`parse_email_draft_content` (`crates/mp-core/src/draft.rs`) recovers it on the failure path only: when `gray_matter` hands back `Pod::Null`, it runs the same `yaml_rust2::YamlLoader` over `parsed.matter` and carries the error in the chain as `FrontmatterSyntaxError { line, reason }`, which the daemon's diagnostic reads its line from.
`parsed.matter` is trimmed, so the file line is the opening delimiter plus the blank lines the trim dropped plus the block line.
yaml-rust2's duplicate-key error names whichever key the mapping holds last and points past the value, so the key and the line of its second copy come from a scan of the parser's events, run only once the loader has refused the block over a duplicate.
A refusal by value rather than by syntax, such as a numeric `id:` (#0083), loads cleanly, which is exactly right: it has no position, and the diagnostic reports `null` instead of pointing the user at an innocent line.
The diagnostic keeps the line out of its message, so the `-32010` refusal puts `line N: ` in front of it for the clients that print only the message (the TUI, the desktop without a payload).

## A handle whose id names its directory needs the id before it has a path

`HandleTable::materialise` mints the id and takes the file's `path`, and the file lives at `<runtime>/handles/<id>/<name>`: the path cannot be built before the id exists, and the id is not handed out before the call that wants the path.
Calling `materialise` with a placeholder and fixing the entry afterwards would leave the table's own bookkeeping lying about where the file is.

The seam is two-phase instead: `mint_id` returns an id no live handle holds, the caller writes the file under it, and `materialise_with_id` records the handle at the path that now exists.
`materialise` stays exactly the contract, as `materialise_with_id(self.mint_id(), …)`.

## A table whose clock is a parameter must not read the wall clock anywhere

`HandleTable` takes `now` in `materialise`, `pinned_blobs` and `expire`, which is what makes every expiry assertion arithmetic instead of a sleep.
`release` has no `now`, and making it consult `Utc::now()` anyway breaks every in-process test that mints at a fixed instant in the past: the handle is minted at `t0` and released at `t0`, but a wall clock says it expired two years ago.

So `release` is a plain removal, and "an expired handle is not releasable" is true because the caller reaps first (`reap(&table, Utc::now())` at the top of every handle method) rather than because `release` checked.
Once one method of a type takes its clock as a parameter, every method of that type has to.

## A `notify_one` consumed by a registered waiter stores no permit

`tokio::sync::Notify` holds at most one permit, and `notify_one` only stores it when no waiter is registered.
Called while a task is parked in `notified().await`, it wakes that task and leaves the permit count at zero, so a gate opened once releases exactly one waiter however many arrive afterwards.

`a_second_tick_joins_the_running_one_and_the_body_runs_once` in `tests/daemon_account_runtime.rs` gated three tick bodies on one `Notify` and notified it once: the first body was already waiting, consumed the wake-up, and the third body parked until the test's 20 s deadline.
The fix is a second `notify_one` issued with no waiter registered, which is the call that actually stores a permit for the body that has not started yet.

A gate meant to be opened N times is a `Semaphore` with N permits, or a channel; `Notify` is a wake-up, not a counter.

## A `pgrep` set difference cannot prove a fixture leaked nothing

`cargo test` runs the `#[test]` functions of one binary on several threads, so a sibling test's daemon is legitimately in `pgrep -af '[m]p daemon'` while this one checks, and so is a daemon the developer started by hand.
The first cut of `tests/daemon_parity_harness.rs` took a `pgrep` snapshot before the fixture started and diffed it against one taken after `stop`; the assertion and its own failure message called `pgrep` twice and disagreed, because a sibling fixture appeared between the two calls (`no daemon this test started is still listed: []`).

The property a hygiene test can actually assert is about one pid: `pgrep -af` prints it first on the line, so `pgrep_line_for(pid)` is exact, race-free against siblings, and unaffected by anything the test did not start.
Whole-list emptiness is a statement about the host, not about the fixture.

## `tests/support/` is a module directory only while it has no `main.rs`

Cargo autodiscovers `tests/*.rs` **and** `tests/*/main.rs` as integration-test targets.
A shared helper module therefore lives at `tests/support/mod.rs`, reached by `mod support;` from each test binary that wants it; adding `tests/support.rs` or `tests/support/main.rs` turns it into a test binary of its own with no `#[test]` in it.

The cost of the arrangement is that each test binary compiles its own copy of the module and warns about every item it does not use, which is what the `#![allow(dead_code)]` at the top of `tests/support/mod.rs` and `tests/support/parity.rs` is for.

## The command name a daemon policy is written in comes from clap, not from a match

`needs_daemon` is written in the names a user types: `daemon`, `dump-keys`, `config path`.
Deriving them from a 40-arm match over the `Commands` enum would restate every `#[command(name = …)]` clap already knows, and a renamed variant would silently move a command on or off the no-daemon list.

`Cli::parse()` is `from_arg_matches(command().get_matches())`, so splitting it into those two lines costs nothing and leaves the `ArgMatches` in hand: `matches.subcommand_name()` and the nested one on the inner matches give the typed names, kebab-case included, with no second source of truth.
`get_matches` answers `--help` and `--version` and exits exactly as `parse` does, so the help surface does not move.

## A test that needs "a start that never becomes ready" can hold the start lock itself

`MAILYPOPPINS_DAEMON_FAIL_START=1` produces a daemon that dies, which the start routine detects through `try_wait` and reports immediately: a good test of the diagnostic, and no test at all of the timeout, because it never spends the budget.

`flock`ing `<root>/runtime/daemon.start.lock` from the test body is the other case.
The client's auto-start cannot take the lock, concludes another starter is ahead of it, and waits out its whole bound for a readiness nobody will deliver, which is what makes `elapsed >= budget` assertable at 800 ms instead of at the five-second default.

## `MAILYPOPPINS_DAEMON_REQUIRE` cannot see a command that returns early

The check runs at the bottom of `main`, so any handler that `return Ok(())`s before it is invisible to the guard.
`mp search --local` does exactly that (`src/main.rs`, the `if local` branch), and a routed-vs-oracle comparison of it passes byte-identically while the command is still answering in process: the parity assertion is honest and the routing proof is vacuous.
`mp list-messages --daemon` avoids it because its early return calls `enforce_routing` by hand, and the comment there says every early return owes that line.

The proof that does not depend on the guard is `mp_no_daemon(args, root)`: with nothing listening and auto-start off, a command with no in-process path left cannot answer at all and exits 4.
`tests/daemon_read_slice.rs::no_read_command_can_still_answer_without_a_daemon` is that assertion for the read slice, and it is what a T unit should reach for whenever "did this really route" matters.

## A routed refusal must come back typed, or parity breaks on every error row

`daemon_call` printed `✗ {message}` and exited 1, which is right for a debug surface and wrong for a migrated command: the pre-daemon binary reported the same failure as an `anyhow` error, so `main` printed `Error: {message}` on stderr.
Two shapes for one failure is a byte difference in every parity row that refuses, and the read slice has nine of them.

`daemon_try_call` hands the `RpcError` back instead, and `refusal(account, error)` turns it into the error the command has always raised: `account_not_ready` becomes `received_store`'s own sentence, which the client owns because the daemon's wording is about a store rather than about received mail, and everything else travels as the daemon worded it.
Both then leave through `main`'s error path, which is where the oracle reported them.
The general rule for the remaining slices: a refusal the user sees may not depend on which process did the looking, so the client maps codes back to the sentences the command already had rather than inventing a routed dialect.

## Field order survives a round trip through the daemon because the struct owns it

`mp mail show --json` and `mp util dump-mailbox --json` are pinned byte for byte, and both now cross a socket, which raises the question of whether `serde_json`'s map ordering can move a key.
It cannot, and the reason is worth writing down: the daemon serialises the struct into a `Value`, and the client deserialises that `Value` back into the same struct and serialises *it*.
Whatever order the intermediate map had, the printed order is the struct's declaration order at both ends, so the wire format is free to sort keys and the output still cannot drift.
That is also why `message.get` returns `read_cmd::ShownMessage` verbatim rather than a projection of it: one owner for the shape, one place where a new field appears.

## An absent `limit` is `i64::MAX`, not `usize::MAX`

`store::search::search_ast` binds `limit as i64`, so `usize::MAX` arrives as `-1` and SQLite reads a negative `LIMIT` as "no limit".
It happens to produce the right answer, by two bugs cancelling, and it would stop doing so the moment the bind changed.
`message.search` spells "every hit" as `i64::MAX as usize`, which the store binds as the number it is.

## A legacy CLI suite starts leaking daemons the moment its command routes

`tests/cli_read_surface_integration.rs` and `tests/dump_mailbox_integration.rs` invoke `mp` as a subprocess against their own temp root and assert on its bytes.
They keep passing after P4-U4, because auto-start does its job: no daemon is listening, the client starts one, the output is identical.
What they do not do is stop it, and `mp daemon run` detaches into its own session, so each such test leaves one daemon alive against a `TempDir` that is deleted a moment later, and `pgrep -af '[m]p daemon'` is no longer empty after a test run (7 from the first file, 4 from the second, measured per suite).

The daemon has no idle shutdown (`daemon.status` advertises `idle_shutdown_seconds: null`), so a stray never collects itself.
Only the P4 harness cleans up: `DaemonFixture` kills its child in `Drop`, and `support::parity::stop_daemon` ends a daemon an auto-start produced, which is not this process's child.

Every remaining slice inherits this the moment it migrates a command a pre-daemon suite runs as a subprocess.
The two fixes are to give those suites a fixture (or `stop_daemon`), or to teach the daemon an idle shutdown; until one lands, a full `cargo test --workspace` needs `pkill -f 'target/debug/mp daemon run'` afterwards.

## A daemon-side resolver has to be as fresh as the index rebuild it replaced

The pre-daemon binary rebuilt the drafts index from the directory at the start of every draft command, which is what makes `mp new … && mp mark-approved …` work and what lets an agent write a file that the next `mp list` shows.
`draft.approve` (P3b-U10) resolved through the watcher's *settled* inventory instead, which is right for a watcher and wrong for a resolver: a draft written a millisecond ago has not settled, and a poll plus a debounce is up to a second of "no such draft".
It would also answer with a stale path for a second after a rename, which is exactly what `renaming_a_draft_keeps_its_selector_working` pins.

So the draft slice resolves from a fresh scan (`store::drafts::index_dir`, which is `refresh_reporting` minus the SQL) and keeps the watcher only as the fallback of the two mutators, because a file that will not parse has no `id:` and is announced under its stem: that stem is the id `draft.approve` refuses `draft_invalid` for, and a scan reports such a file as skipped rather than as a row.
The scan costs one `stat` plus one parse per file of one directory, opens no store and takes no engine lock, so the property P3b-U10 wanted survives.

## A wire row may keep a distinction the index drops, and let the client re-apply it

`store::drafts::DraftRow::subject` is `non_empty(...)`, so a draft with `subject: ""` has `None` there and `mp draft list` prints no subject line for it.
`DraftEntry::subject` deliberately carries `Some("")` instead, because the row is also a GUI's model and "the file has an empty subject" is not "the file has no subject".
The rendering rule moves to the client, which prints the line only for a subject that is there and not blank, and the CLI bytes stay what they were.
The general shape: when a wire type is richer than the projection a command printed, the command's rule moves into the renderer rather than the payload being flattened to fit it.

## `mp new`'s From line came from the SMTP config, and now comes from the account

`mp new` wrote `from: {smtp_config.default_from}`, and `SmtpConfig::load` falls back to a placeholder `user@example.com` when it cannot read a password, so a machine with no secrets wrote drafts from a made-up address.
`draft.create` writes `account.default_from`, which is what `SmtpConfig::load` copies when it succeeds and what the user actually configured when it does not.
The same applies to the dry run's `From:` line for a draft with no `from:` field.
Nothing in the parity table sees it (every fixture draft carries a `from:`), and it is a fix rather than a drift, but it is the one byte of the slice a broken secrets backend can move.

## `mp daemon run` returns before `main` opens the secrets backend

`main` answers `Commands::Daemon` and exits at the top of the function, ahead of `init_secrets_backend`, which is right for every daemon command and wrong the moment a method needs a credential: `Backend::resolve` inside the daemon would have failed with `secrets backend not initialized -- call secrets::init() first` instead of the `Secret '…' not found. Run \`mp config set-password\`.` sentence the pre-daemon binary produces, and the parity row is that exact sentence.

`message.archive` and `message.delete` therefore call `secrets::init(snapshot.config.secrets_backend)` themselves, immediately before `Backend::resolve`, as `config.set_password` does; the opener is idempotent.
Since PERSO-170 the daemon also opens the backend at startup, but only once a configuration loaded (next entry): a daemon that starts with no `config.toml` and later reloads one naming `secrets_backend = "keyring"` would otherwise have locked in the encrypted file, since the first kind wins.

## A `Store` is not `Sync`, so a daemon method may not hold one across an `await`

`Method::call` returns a `BoxFuture<'a, …> + Send`, and `rusqlite`'s statement cache is a `RefCell`, so any future holding a `&Store` across an await point fails to compile with "future cannot be sent between threads safely".
Every earlier method got away with it because store work is synchronous; the two message mutations do not, because the local commit and the server drain are one unit (`pending_ops::run_and_settle`) and splitting them to satisfy the scheduler would change what the command promises.

The fix is `tokio::task::spawn_blocking` plus `tokio::runtime::Handle::current().block_on(…)` inside it: the store never leaves the blocking thread, and the drain's own network I/O still runs on the daemon's runtime through the handle that thread blocks on.
The CLI never hit this because `#[tokio::main]` block-drives `main`'s future, which needs no `Send`.

## An exhaustive key assertion is a wall across every additive protocol field

`tests/daemon_handles.rs` asserts a materialisation answers *exactly* `["bytes", "expires_at", "handle", "path"]`, sorted.
That is a good assertion for the shape it pinned and it makes an additive field impossible: P4-U7's contract adds `name`, both files are committed, and no implementation satisfies both.
The same shape bit `DRAFT_COMMANDS` in `tests/daemon_draft_slice.rs`, a five-name list beside a ten-name one, when `draft.discard` joined the family as a command.

A contract test that means "these keys and no others" is worth writing; what it costs is that the unit adding a key has to reconcile it in the same commit, which the T unit that grows the contract should do rather than leave to the implementer.

## A daemon that syncs an account is not the process that can be refused its own lock

`sync.quick` and `sync.full` run the pass through `sync_mailboxes`, which takes the account's `store.lock` for the length of the call and answers `Ok(None)` when another engine holds it (#0122).
That is exactly right for a daemon with no account runtime, which is every Phase 4 daemon, and exactly wrong for one that has started a runtime: the runtime holds `store.lock` for its whole lifetime, `flock` is per open file description rather than per process (`src/engine_lock.rs`), so the pass opens a second description of a file its own process already locked, contends with itself, and reports `blocked` for work nobody else is doing.

So a pass routes through `tick_and_commit`, the runtime's own tick, when a live runtime exists, and through the guarded call only when none does.
The tick carries neither a mailbox subset nor `--dry-run`, so a request that names either still takes the guarded path. Until P5-U8 that was answered `blocked` by this daemon's own runtime; the process-local engine gate below means it takes a turn and runs instead, and a tick that can carry a subset is in PERSO-223.
The general shape: any daemon-side call to a `*_guarded` entry point has to ask first whether this process is already the engine.

## A client that renders an operation has to bootstrap before it starts one

`mp sync` prints its drain lines from `operation.progress` and its summary from what `operation.finished` carried, and both are `state.event` notifications that reach *bootstrapped* connections only.
A client that calls `sync.quick` on a fresh connection and then waits for events waits forever, with the operation finishing behind its back.

`state.bootstrap` first, then the call: the events queued between the two are released in revision order after the bootstrap's response frame, so nothing is missed and nothing arrives twice.
Polling `operation.status` instead would have been simpler and would have lost every progress report but the newest, which is the one place a drain report lives.

## `--dry-run` is not a prefix

`mp sync --dry-run` prints `✓ [dry-run] Synced: 3 email(s) to download`, and the pre-daemon binary built that by threading a `prefix` variable through eleven `println!` calls *and* switching one verb.
A client rendering the same lines from a payload has neither, so `mp_client::format` grew `sync_cli_lines_dry_run` beside `sync_cli_lines` rather than a caller-side string splice: the prefix goes after the glyph, not before it, and "ingested" becomes "to download" only on the branch where nothing was already present.
Splicing at the call site would have put `[dry-run] ` in front of the glyph on every line and still got the verb wrong.

## A padded, coloured column cannot be rendered from a colourless formatter

`mp outbox list` prints `format!("  {:>4}  {:<20} {}  {}", id, state, updated, message_id)` with a *coloured* `state`, and `colored`'s `Display` honours the formatter's width only while colours are off: on a terminal it writes the escape sequences itself and the padding is silently dropped.
So the pre-daemon binary already produced two different layouts, and a parity comparison, which runs with stdio piped and colours off, only ever saw the padded one.

`mp_client::format` is colourless by contract, so `outbox_cli_lines` owns the padding and the CLI puts colour back with `paint`, which only recognises a leading glyph.
The state column and the dimmed timestamp therefore lost their colour on a terminal; the bytes a test compares did not move.
The general shape: a line whose colour is *inside* a width specifier cannot be split into "render here, colour there" without choosing which of the two layouts to keep.

## The clock is what makes `mp outbox retry` mean now

An APPEND that failed arms a 30-second backoff on its row (`outbox::backoff_secs`), and every drain compares `row.updated + backoff` against a `now` it is handed.
A retry that passed `unix_now()` would therefore re-arm the row, open the drain and skip it, which reads to the operator as a retry that did nothing.

`send::resume_outbox_at` and `drain_account_at` take that clock, and `send.outbox_retry` hands them `unix_now() + BACKOFF_MAX_SECS`: an operator who names one row means now, and the periodic drivers keep waiting because they still pass the real clock.
`drain_guarded_at` already took a `now` for exactly this reason and `max`es it against the wall clock per sweep, so an injected future timestamp stays authoritative.


## A client that follows an operation has to subscribe first

`operation.progress` and `operation.finished` are `state.event` notifications, and the daemon fans them out to subscribers.
A connection becomes one by calling `state.bootstrap`; a connection that never did receives nothing, and `await_operation`'s `connection.next_notification()` then blocks until the test's timeout rather than failing.
Every routed command of the admin slice waits on an operation, and five of them hung on exactly this before `operation_session` (connect, then bootstrap) replaced the bare `daemon_connection`.

The symptom is a command that produces its first line and then never returns, with the daemon idle and the operation already `succeeded` in `operation.status`.
Polling would have hidden it, which is the reason the subscription is easy to forget: nothing in the call sequence says the answer arrives on a different channel than the request.

## Move the renderer before you move the caller

`mp contacts search` prints Nerd Font glyphs, `mp cutover` prints five more, and `mp store gc` prints a byte-count formatter that differs from the one three modules away.
Routing any of those commands means a second process holds the data, and the tempting shape is a second copy of the `println!` block beside the first.

The copy is where a byte-parity slice dies: a glyph retyped from a terminal render is not the glyph in the file, and nobody sees the difference until the oracle does.
So the renderers were extracted first - `contacts_cmd::print_search`, `calendar_cmd::print_report`, `cutover::print_report` - taking plain data rather than a store handle, with the direct path calling them with data it read and the routed path calling them with data off the wire.
The extraction diff is deletions and re-indentation; not one literal was retyped.

## Strip the `#[allow(dead_code)]`, then let the compiler write the deletion list

Thirteen items in `src/main.rs` carried `#[allow(dead_code)]` with a comment naming the unit that would delete them, and reading the file to find which of their *callees* had also become unreachable would have been a manual reachability analysis over 4 400 lines.

Removing every one of those attributes in one pass and running `cargo build` produces the list instead, and running it again after each round of deletions produces the next: thirteen items, then three unused imports, then nothing.
Two of the thirteen (`drafts_store`, `drafts_store_reporting`) were reachable only from each other and would not have shown up until the first was gone.

The same trick does not work in the library, because a `pub` item is never dead to rustc.
There the question is "who calls this", and `rg` over `src/`, `crates/` and `tests/` answers it: `cmd_oauth2_login`, `cmd_set_password` and `cmd_reset_secrets` had no caller anywhere, which is what made deleting two whole modules safe.

## A boundary allow-list is worth more with a reason column than at zero

The Phase 4 gate asked for "no CLI handler opens a store, a secret backend, a network backend or an engine lock", allow-list driven to zero.
It landed at seventeen, and every one of the four causes is a contract that a T unit's test file pins shut: `config.get` is contracted *not* to probe a secret, the config family is pinned at nine methods by a `const _: () = assert!(...)`, and the `message.*` arrays are pinned by their own slices.
Closing any of them meant editing a pinned test to make an implementation fit, which is the thing the convention exists to prevent.

So the list is `CLI_ENGINE_RESIDUE`, an inline `(file, symbol, reason)` table in `tests/architecture_boundaries.rs`, and the test fails as loudly on a row that *went away* as on one that appeared.
A number with no reasons beside it says "seventeen"; the table says "six because `mp search`'s server leg was never contracted, three because a redacted read may not probe a keyring, five because a wizard is one interactive transaction, three because the preamble runs before any socket exists".
The second is the one a later phase can act on.

## Substring matching is enough to police a boundary, once comments and test modules are gone

`CLI_ENGINE_RESIDUE`'s scan looks for literal substrings (`Store::open`, `get_secret(`, `imap_client::`) rather than parsing Rust, because a boundary test that needed a front end would be a second compiler to maintain.

Two things make it hold. Line comments are stripped first, so a doc comment saying "the error surfaces later when `SmtpConfig::load` is called" is not a call. And `#[cfg(test)] mod … { … }` blocks are stripped whole with matched braces, because a unit test that opens a store is the engine's own test living in that file for want of anywhere better, not a CLI handler. `src/read_cmd.rs` and `src/cutover.rs` both have one, and both would otherwise be permanent false rows.

## `current_dir()` in library code is a bug the moment a daemon calls it

`send::resolve_attachment_paths` absolutised a draft's relative `attachments:` entries against `std::env::current_dir()`, which was right for exactly as long as the process that sent the mail was the process the user typed in.

After P4-U12 every send runs inside the daemon, `daemon::lifecycle::spawn_detached` sets no `current_dir`, and an auto-started daemon therefore inherits whichever directory the first client happened to be standing in and keeps it for its whole life. `attachments: [report.pdf]` resolved there.

The client could not fix it either: no attachment path crosses the wire, because `send.draft` carries a selector and the daemon reads the draft file itself, so there was nothing for `client::absolutise` to rewrite short of editing the user's draft on disk. The anchor became the draft file's own directory, which is the one location both processes agree on, and it is a *parameter* of the function now. That is the general shape: a library function that resolves a relative path takes the anchor from its caller, and only the outermost client-side layer is allowed to ask the environment where it is standing.

The grep that finds the rest is `rg 'current_dir\(\)' src/` outside `src/daemon/client.rs` and `src/main.rs`.

## `MAILYPOPPINS_DAEMON_REQUIRE=1` cannot be set on a run that has to auto-start its daemon

`REQUIRE` is inherited by every child, and the child an auto-start spawns is `mp daemon run`, which is on the no-daemon list.
`main` refuses that combination on purpose - "`mp daemon run` is on the no-daemon list, so `MAILYPOPPINS_DAEMON_REQUIRE` cannot be satisfied" - so the daemon exits 1, the start fails, and the client that asked for it reports exit 4 for a daemon that would have started perfectly without the variable.

A smoke test that wants both starts the daemon first (`mp daemon start`, no `REQUIRE`) and only then runs the command under `REQUIRE=1`.
`tests/support/parity.rs` does exactly this, which is why the suites never met it; a by-hand run in a pty does.

## A tokio connection belongs to the thread whose runtime created it

The TUI's main loop is synchronous and `mp`'s `main` is `#[tokio::main]`, so there is no thread that can both paint frames and await a call: blocking on the current runtime from inside it panics, and an async `run_loop` would put frame painting on a worker thread.

The obvious fix - connect in `main`, hand the `Connection` to the TUI - does not work either. `mp_client::Connection` holds a `tokio::net::UnixStream` registered with the I/O driver of the runtime that created it, so a handle moved onto a second runtime is bound to a driver that is not running.

`src/tui/session.rs` therefore spawns a thread, builds a current-thread runtime *on it*, and connects *there*; the UI thread posts calls over a channel and gets answers back through a closure. The rule generalises: move the work to the runtime, never the resource.

## `script -q` reports its own exit status, not the command's

`timeout 25 script -qc "mp" /dev/null; echo $?` prints 0 whatever `mp` did, which makes a pty smoke test look like it passed.
`-e` is the flag that propagates the child's status, and the typescript file records it either way as `[COMMAND_EXIT_CODE="4"]` on the `Script done` line.

## An event that names a row by uid cannot be applied to a list keyed by row id

The daemon invalidates and removes a message as `message:<account>/<mailbox>/<uid>`, because that is the resource its mutation methods already publish. The TUI holds every row as `MessageRef(messages.id)`, because a row id survives the move and the UIDVALIDITY reset that a uid does not (#0050). Both are right, and neither can be derived from the other without the store.

So a client that receives one and holds the other needs a table, and the only place both are visible is the listing decode: the wire row carries `id` and `uid` together exactly once, when the list is built. `src/tui/queries.rs` keeps `(account, mailbox) -> (uid -> id)` from there, replaced wholesale per listing, and a uid the table does not know answers "refetch" rather than guessing at a row.

The trap is that the two numbers are often equal in a fixture - ingest a mailbox in order and `uid == id` for every row of it - so an implementation that matched a uid against a row id passes the test suite and corrupts the second mailbox a user opens. Seed the oracle mailbox second, or check the two columns really differ, before believing a delta test.

## `cargo test --lib golden_frames` counts 42 frames, not 20

The filter is a substring over the whole test path, so it matches `ui::golden_frames::` and `ui::golden_frames_daemon::` alike. The hand-built family alone is `--lib 'ui::golden_frames::'`, with the trailing `::`; the daemon-backed one is unambiguous already. A report that says "20 golden frames" and a run that says 42 are the same run.

## The data-root override is thread-local, and `spawn_blocking` leaves the thread

`config::test_env::TestDataDir` points `store_path` and friends at a tempdir *for the calling thread only* (#0077, so no test mutates the process environment). An in-process daemon fixture that exercises a **query** never notices: `message.list` and `message.get` run on the current-thread runtime the test built, which is the test's own thread.

A **command** does notice. `message.archive` and `message.delete` hop to `tokio::task::spawn_blocking`, because a `Store` is not `Sync` and the local commit and the owed server op are one unit that must not be split across an `await`. The blocking thread has no override, so it resolves the account's store under the developer's real data directory, finds no file, and the method refuses with `-32006` "alice has no local store to read yet" over a fixture that plainly has one.

The fix is three lines on the runtime the fixture builds:

```rust
let root = crate::config::mailypoppins_data_dir();
tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .on_thread_start(move || {
        std::mem::forget(crate::config::test_env::DataDirOverride::set(&root));
    })
```

`on_thread_start` runs for the blocking pool too, and the guard is forgotten rather than held because the thread it belongs to dies with the runtime, which dies with the fixture. `src/tui_tests/actions.rs` is the first fixture that needed it; any future one that drives a command rather than a query needs it too.

The long queries hop too: a list, a search, `mailbox.list`, a stream's pages and a `message.html` the markup cache does not hold run through `methods::read_off_thread`, so their milliseconds of SQLite do not hold a runtime worker. In a unit test build that helper carries the calling thread's data root onto the worker for the read's run, so a `#[tokio::test]` that sets `TestDataDir` on its own thread still finds its store; a bare `spawn_blocking` added beside it does not, and resolves the sandbox's empty data directory instead.

## A YAML value with a colon in it is a draft file that does not parse

A test fixture that writes a draft by hand and then asks the daemon for it by id gets `no match for <id> in the drafts index of <account>/drafts`, which reads like a resolution bug and is not one: `subject: Re: Hello` is not YAML, the frontmatter fails to parse, `index_dir` returns the file under `skipped` instead of `rows`, and no id resolves to it.

`crate::store::drafts::index_dir(&crate::config::drafts_dir(account))` returns `(rows, collisions, skipped)`; a fixture that is not finding its draft should print `skipped.len()` before it looks anywhere else. Real drafts are written by `create_draft_from_source`, which quotes the subject; only hand-written fixtures hit this.

## A spec array pinned by a compile-time assertion is a wall, and there is a door beside it

`tests/daemon_mutation_slice.rs` holds `const _: () = assert!(MESSAGE_MUTATION_METHOD_SPECS.len() == MUTATION_METHODS.len());` over its own two-name list, and `tests/daemon_draft_slice.rs` does the same for ten. `MESSAGE_READ_METHOD_SPECS` is pinned at three by `tests/daemon_read_slice.rs` and `DRAFT_METHOD_SPECS` at ten by three files. Adding a method to such a family fails to *compile* the test, naming the constant, which is the assertion working.

Do not grow the pinned array and do not edit the list. Declare the new slice in an array of its own and register both: `MESSAGE_SERVER_METHOD_SPECS` (P4-U10), `MESSAGE_QUEUE_METHOD_SPECS` (P5-U6), `MESSAGE_MARKDOWN_METHOD_SPECS` (#0126, P5-U10c) and the one-element arrays `message.thread` and `draft.create_from_message` got in P5-U10d are all that, each registered by chaining onto the family's loop and served by the family's own type, and each saying so in its doc comment. One method type can serve every array, the dispatcher sees one family, and the wire cannot tell there were ever two arrays. What the pinned test keeps saying is what its own slice declared, which is what it was written to say.

Five instances now, which makes it the default rather than the exception: grep the array's name across `tests/` before growing it.

## A `tokio::spawn`ed operation never finishes on a current-thread runtime nobody is blocked on

An in-process daemon fixture built on `Builder::new_current_thread()` serves every query and every command, and then hangs the first time a test drives an **operation**. `sync.*`, `send.*`, `calendar.*` and `contact.rebuild` all answer `{operation_id}` from the method body and do the work on a `tokio::spawn`ed task. A current-thread runtime only drives its tasks while something is inside `block_on`, and a fixture's `block_on` returns the moment the method body is done, so the spawned task is polled once at most. A caller then polls `operation.status` for ever and the operation sits in `running`.

`Builder::new_multi_thread().worker_threads(2)` fixes it: the spawned task gets a worker of its own and settles while the poller is between calls. Keep `on_thread_start` (the entry above) - it covers the worker threads as well as the blocking pool. `src/tui_tests/daemon.rs` is the fixture; the symptom is a test that runs for over sixty seconds rather than one that fails.

## A worker thread's `QueryHandle` must not keep the TUI's session thread alive

`Session::close` drops its sender and then **joins** the session thread, whose loop ends when the last sender goes. `Session::handle()` used to hand out a strong clone, so any worker still holding one made `q` block until that worker was done. With a mailbox load that is milliseconds; with P5-U6's sync arm, which polls `operation.status` until the pass finishes, it is however long the mailbox takes, and the symptom is a TUI that paints the quit and then never exits.

`QueryHandle` holds a `WeakUnboundedSender` and upgrades it per call. Quitting closes the channel under every worker, their next call fails with the closed-session error the door already had, and they end. The rule generalises: a handle onto a shared resource that something *joins* on shutdown has to be weak, or the join is a lock on the slowest holder.

## `flock` is per open file description, so a daemon that holds a lock for a runtime's lifetime refuses its own drains

`src/engine_lock.rs` is a `flock` on `<account_dir>/store.lock`, and every guarded path (the outbox drain, the mutation-queue drain, the sync ingest) takes it for the length of one pass. An account runtime holds it for its whole *lifetime*, which is what makes the daemon the account's engine. The two are incompatible in one process: `flock` is per open file description, not per process, so the `send.draft` running inside that same daemon opens the lock file a second time, contends with its own runtime, and skips the drain it owes. The symptom is a message that goes out and whose Sent copy is never filed (`SentPendingAppend` for ever), and nothing in the log says "refused" any louder than a `debug!`.

The fix is two entry points, not one. `EngineLock::hold_for_runtime` announces in a process-local registry that this process is the account's engine; `EngineLock::take_turn_at`, which every guarded pass calls now, checks that registry first and takes an in-process gate instead of a second description. One pass at a time either way, which is the invariant #0116 wants, and `try_acquire_at` keeps meaning exactly "take the lock" for the runtime and for a test asking whether anybody holds it.

## A daemon that opens an account's store creates it, and an empty store is not the same answer as no store

`ReadPool::open` opens SQLite read-write, so starting an account runtime for an account nobody has ever synced *materialises* its database. Every read and mutation method then answers an empty list where it used to refuse with `-32006` and the sentence `<account> has no local store yet, so no received mail can be addressed; run `mp sync` first`. Five parity suites are built on a fixture account that is configured and deliberately storeless, and all of them went red the moment account runtimes were turned on by default (P5-U8).

An account with no store therefore gets no runtime and is reported `blocked` with the sentence that says what to do. The cost was that it stayed that way until the next daemon start, closed on 2026-10-21 when a new account began to sync on its own and turn ready without a restart. The general rule: "open it and see" is not a probe when opening creates.

## A `tokio::select!` arm that builds its timer inside the loop never fires under a poller

The TUI's session thread waits for a daemon to come back with `select! { call = inbox.recv() => …, _ = sleep(gap) => reconnect() }`. Written that way the `sleep` future is constructed fresh on every iteration, so every refused call - and the UI thread polls its session while it waits - resets the timer and the reconnect branch is never reached. It looks exactly like a reconnect that does not work, for as long as anything is asking.

`tokio::time::sleep_until(deadline)` with the deadline computed *outside* the loop fixes it: the future is rebuilt each iteration and still expires at the same instant. Any `select!` whose other arm is hot needs a deadline rather than a duration.

## A test module widening an architecture allow-list is the architecture widening

`tests/architecture_boundaries.rs` walks every `.rs` file under `src/tui/` for engine imports, `#[cfg(test)]` modules included, and its doc comment says why: "an import inside a `#[cfg(test)] mod tests` block is still a dependency of the client crate on the engine". A daemon-versus-store equality test needs a seeded store, so the obvious `use crate::store::{BlobStore, Store};` at the top of a new TUI test module took the allow-list from 11 rows to 13 and turned the gate red (P5-U10).

Putting the fixture in the module the *engine* side owns fixes it: `reconcile::tests::AmbientFixture` seeds the store, answers the store-backed oracles, and the TUI test module imports one non-engine path. The rule is general: when a boundary gate counts imports rather than call sites, the fixture belongs on the far side of the boundary, not in the file that asserts across it.

## The daemon migration's hard part is the modules the engine allow-list does not scan

`ENGINE_MODULES` is eleven names (`store`, `sync`, `send`, `imap_client`, …) and the file says the shared modules are "deliberately absent". That is right for measuring the *engine* boundary and misleading about the cost of a crate move: `src/tui/` reaches twenty root-crate modules, and the fourteen the gate does not scan (`config`, `parse`, `types`, `selector`, `search`, `draft`, `contacts`, …) are the ones that stop `clients/tui` compiling. Their closure is ~15 000 lines across sixteen modules, six of which need splitting (`selector` and `reconcile` read the store, `search` calls `imap_client`, `draft` writes through `outbox`).

An allow-list at zero therefore does not mean a crate can be extracted. If a plan unit says "move X to its own crate", price the *whole* `crate::` reference set of X first, not the subset a boundary test happens to record.

## The `/tmp` tmpfs is too small for a full parallel run, and the failure does not look like a resource failure

Most of the ~2200 tests build a sqlite store inside a `tempfile::tempdir()`, and on this box `/tmp` is a RAM-backed tmpfs the kernel caps per user at 80% of its size. A full parallel run exhausts that ceiling and the tests report `Disk quota exceeded` and `SQLITE_IOERR`, which reads as a store bug rather than as the suite running out of room. The workaround, `TMPDIR=/var/tmp cargo test --workspace`, was recorded in handoff notes from 2026-08-07 onward and in ticket 0124, but only as a sentence in front of a command, so any session that did not read those notes ran without it.

`[env] TMPDIR = "/var/tmp"` in `.cargo/config.toml` removes the discipline: cargo applies that table to the processes it spawns, test binaries included, so `std::env::temp_dir()` resolves to disk with nothing at the call site. `force` is deliberately off, so an explicit `TMPDIR` from the caller still wins. Agent scratch is the same lesson learned the hard way from the other side: the 2026-09-09/10 stub-proof sessions left 9 GB of worktrees in `/tmp` and 17 GB of `CARGO_TARGET_DIR` trees in `~/.cache`, and the `/tmp` half broke unrelated tooling days later. The general rule: an environment precondition a run depends on belongs in the repo's own config, not in a sentence somebody has to remember to type.

## A log two processes append to can tear a line, so a parser has to anchor on the timestamp

The first-paint harness of P5-U11 read the TUI's own `[TIMING] tui_draw` line out of `<data_dir>/logs/mailypoppins-YYYY-MM-DD.log` and subtracted the exec instant. About one run in six came back at 250 to 290 ms where its neighbours were at 7 or 35, which looks exactly like a real tail and is not one: the client and the daemon both write to that file through `simplelog`, which emits a record in more than one `write`, so a concurrent record can land in the middle of one and leave a line beginning `[INFO] [TIMING] …` with no timestamp on it. A naive `grep -m1 'tui_draw done'` then matched the torn line, failed to parse, or skipped to the *next* frame, which is one 250 ms idle tick later.

Matching only `^[0-9]{4}-[0-9]{2}-[0-9]{2} .*tui_draw` removed the whole family of outliers, and the medians went from a bimodal 35/85 to a 34-36 band. The lesson generalises past this harness: anything that measures mp by reading its log has to anchor on the timestamp at the start of the line, and an outlier distribution that is bimodal rather than long-tailed is usually an artifact of the instrument rather than a property of the thing.

## A manual key checklist needs a fixture arranged for it, or it proves nothing

Oracle (d) of the Phase 5 gate is twenty hand-dispatched keys pressed against a real TUI. Three of them scroll, and a fresh session's activity log holds three entries, so `j`, `d`, `gg` and `G` all leave the screen exactly as they found it and a checklist row saying `pass` would be a lie with evidence attached. The same trap sits under `d`/`u` in the search result list, where every fixture body is shorter than the preview pane, and under `o`/`O`, where the hits have to carry attachments.

What made the walk honest was arranging the state first: the activity log filled to its 100-entry cap with a ladder of distinguishable lines (`gt` with a different token each time, so every press leaves `Cannot read 'nNN' as a date`), the search form's attachment toggle turned on so every hit carries a part, and a hit whose body is long enough for a half-page scroll to move text. Then each key's effect is read off the screen rather than assumed. Budget that arranging as part of the walk: it was more work than pressing the keys.

## A ledger's line count is a property of the fixture, not of the thing under test

The rows of `tests/daemon_send_hold.rs` that let a hold fire count what the fake SMTP server took under the draft's own `Message-ID`, never everything it took. A send of `send_fixture::APPROVED` is two transactions, one per recipient, because `widen_approved_draft` puts a second address on the draft's `cc:`; and the account, moved onto the fake servers (`WireServers`, PERSO-331), gets a drainer whose first drain sends the seeded queued row to the same server. So "sent exactly once" is the draft's two recipients with nothing repeated, read by `Message-ID` with `send_fixture::SEEDED_MIDS` left out, and the zero-window row shows it is not about the hold, because it takes the ordinary unheld path and reads the same two.

`tests/daemon_send_slice.rs` had already learned this and says so where it counts by `Message-ID` instead: *"SND-09 is about this message's copy, counted by its Message-ID rather than by the Sent folder's size"*. The general shape is worth naming, because a contract test written against a shared fixture is the easy place to make it: an assertion on **how many** things a shared ledger holds is an assertion about every other thing the fixture seeds, so count the ones you can name (a message id, an address) and never the file's length.

## A daemon started by `mp daemon start` does not inherit the test-only env hooks

A test-only hook exported in the shell that runs `mp daemon start` (`MAILYPOPPINS_DAEMON_FAKE_CALENDAR`, say) does not reach the daemon: the detached child is given an explicit environment (`MAILYPOPPINS_CONFIG_DIR`, `MAILYPOPPINS_DATA_DIR`, `MAILYPOPPINS_DAEMON_START_LOCK_HELD`) and nothing else, which is the right default and is why `tests/support/parity.rs` passes hooks to `DaemonFixture::start_with` explicitly; a hand-driven smoke that wants a hook runs `mp daemon run` in the foreground with the variable set. No hook stands in for SMTP any more (PERSO-331): a send from any daemon dials the account's configured server, so a smoke that sends needs an account whose server answers, which in the test tree is `WireServers` from `tests/support/wire_fixture.rs` and has no standalone binary; an account pointed at an unroutable host shows `Failed to send to all N recipient(s)`, which looks like a hold bug and is not one.

## `watch::Sender::send` with no live receiver leaves the value unchanged

The shutdown coordinator broadcasts "the report exists" on a `tokio::sync::watch` channel built as `watch::channel(false).0`, the receiver dropped on the spot because every reader subscribes for itself. `send(true)` on it does nothing at all: tokio checks the receiver count first and returns `SendError` *before* it replaces the value, so a later `subscribe()` sees `false` and a connection waiting for the signal waits forever. The symptom was a unit test that hung on a shutdown which had already finished, and it would have been a daemon that hung on a stop nobody had connected to watch.

`send_replace` (and `send_modify`) always write, and they are what a state channel wants: the value is the state, not a message to a listener, and whether anyone is listening yet is not the sender's business. Use `send` only where "nobody is listening" is genuinely an error worth hearing about.

## A shutdown that lets the process exit under its connections looks exactly like a crash

The graceful shutdown publishes `daemon.shutting_down` to every bootstrapped connection and then, three steps later, exits. Between the two, each connection task has to wake, drain that event out of its queue, encode it and write it: reading "close every connection" as "the kernel closes them when we exit" loses the event whenever the daemon is idle enough to finish the remaining steps in one scheduling round, and a client that never saw the announcement cannot tell an orderly stop from a crash. SIGTERM is the sharp case, because it has no `daemon.stopped` reporter whose round trip would otherwise have bought the time.

The fix is to make the close a step rather than a side effect: every connection wakes on the same settled signal, writes out what it was queued, and returns; the driver waits, bounded, for the subscriber count to reach zero before it signals the accept loop. The general rule is that any last message a server owes its clients needs an observable that says it was taken, and process exit is not one.

## simplelog writes the target and the thread only at `DEBUG` and below

A line of `<data_dir>/logs/mailypoppins-<date>.log` is not one format. `WriteLogger` writes a field when `config.<field> <= record.level()`, and the default `Config` sets `time` and `level` to `Error` (so both are always written, `Error` being the smallest `LevelFilter` above `Off`) but `thread` and `target` to `Debug`. An `INFO` line is therefore `2026-09-21 19:25:59.921 [INFO] message` with no target at all, while a `DEBUG` line is `… [DEBUG] (3) mailypoppins::daemon: message`.

A parser that looks for a `target: ` prefix at every level eats half of any message with a colon in it - `warning: the disk is full` becomes target `warning` - and a parser that requires one drops every `INFO` line. `diagnostic.logs` reads the thread and the target at `DEBUG` and `TRACE` only, which is what the writer emits, and that is a property of the logger's configuration rather than of the file, so it moves if `init_logging` ever changes `set_target_level`.

## A daemon's descriptor count is a high-water mark, and its first reading is not it

The first soak row compared `/proc/<pid>/fd` before and after 200 connect/bootstrap/disconnect cycles and read +8 descriptors, which looks exactly like a leak of one socket per few clients. It is not: a daemon that has just bound its socket is still starting, and what the churn does is finish the startup. The account runtimes come up off the startup path, the read pool opens its two connections on the first read that needs them, and SQLite keeps a further handle per concurrent reader for as long as the process lives. Measured here: 22 descriptors cold, 37 after the first few dozen concurrent clients, and 37 after four thousand more.

So a before/after descriptor assertion has to warm the daemon up first, wait for the count to stop moving, and only then take the baseline - and the "after" reading has to wait for stability too, because a client's `close` returns before the daemon's read sees the end-of-file and the connection task that owns the descriptor is reaped after that. Asserting "back within a small margin of a warm, settled reading" is a real assertion; asserting it against a cold one is a coin toss the daemon loses.

## A registry that keeps history keeps it for the life of the process

`OperationRegistry` held every operation the daemon had ever started so `operation.status` could still answer for one that had finished, which reads as a convenience and measures as a leak: about 0.8 KiB per settled operation, and a daemon that quick-syncs every five minutes accumulates a hundred thousand of them in a year. Nothing in the functional suite could see it - every test starts a fresh daemon and runs a handful of operations - and no absolute memory ceiling would have caught it either, because it only becomes visible at a scale a ceiling generous enough not to be flaky has already allowed.

What caught it was reading the *same* row's growth at two scales: 200 passes grew the resident set by 0.6 MiB and 3600 grew it by 2.7. That is the shape to look for in a soak, and it is why every row of `tests/daemon_soak.rs` prints its numbers instead of only asserting a bound. The cap that fixed it also made the daemon markedly faster under load, because `live()` and every disconnect walked the whole table: 113 holds a second became 767.

## A rerun of a benchmark re-takes the baseline column, or it measures the filesystem

The Phase 6 benchmark rerun put its fixture on `/var/tmp` (ext4) where the Phase 4 table had used `/tmp` (tmpfs), which is the right move for a daemon-era measurement and the wrong one to compare against a stored number. Every oracle figure came back 4 to 9 ms above the figure the same binary produced in Phase 4, and a rerun that had quoted the old baseline instead of re-taking it would have reported a uniform regression that is nothing but the disk.

The rule the pre-daemon `workloads.md` already states and this is the demonstration of: a before/after pair is one session, one filesystem, one machine state, and every column of it is taken again. A stored number is a record of what a *past* session measured, not a baseline a later session may subtract from. Where the columns genuinely cannot be re-taken together, the older one goes in the table as a direction rather than as a delta, and the text says which filesystem each was on.

## A wire row that grows is invisible to every test and visible only to a benchmark

`message.list`'s `list` projection carried nine keys per row in Phase 4 and fifteen after Phase 5, when the TUI started reading its list rows over the socket and needed `id`, `to`, `cc`, `reply_to`, `bcc`, `is_invite` and the `flagged` bit. Every test stayed green, because each one asserts on the fields it reads and nothing asserts on the width of a row. The cost is per row and therefore invisible at test sizes: it showed up only in the 5000-row workload, where the per-row cost went from about 9 µs to about 17 and the whole answer from 56 ms to 94.

Two things follow. A projection named `list` is a contract about size as well as about shape, and a field added to it for one caller is paid for by every caller at every row. And a benchmark table is worth re-running per phase for exactly this class of change, which no boundary test, count tripwire or byte-parity oracle can see, since the output the oracle compares is the rendered listing and not the frame that carried it.

## A two-mutex registry needs a written lock order, and one method is enough to break it

`HoldScheduler` keeps the holds in an `armed` map and their arm order in an `order` vector, each under its own `Mutex`. Three of its four methods that need both take `armed` first and `order` inside it; `cancel_all` took `order` for the whole of a `collect()` and reached for `armed` inside the filter closure. That is a deadlock one interleaving away, and both interleavings are reachable from a live socket: `cancel_all` runs from step 2 of a shutdown and from the last client disconnecting, `listing` from `send.hold_status`, `diagnostic.health` and `state.bootstrap` on another connection. Nothing in the functional suite could see it, because every row drives one connection at a time.

Two rules came out of it. Write the order on the struct, because a reader checking a new method against three existing ones will not notice that the fourth disagrees, and a method that needs only the second lock takes it alone and drops the guard before it touches the first: `let doomed: Vec<_> = lock(&self.order).clone();` is the whole fix, and the id that left the map between the snapshot and the cancel is what the cancel's `false` return already meant. Pin it with a row that runs the two methods against each other on two threads and reports through an `mpsc` channel, so the failure is a `recv_timeout` rather than a test binary that hangs until the harness is killed.

## `#[cfg(test)]` does not cross a crate boundary, and a test seam that moves out silently stops firing

Moving eleven modules from the root package into `crates/mp-core` (P5-U10a) is a `git mv` plus a re-export for every one of them but two. `config::test_env` holds the thread-local `$HOME` / `$MAILYPOPPINS_DATA_DIR` overrides that #0077 introduced so that parallel tests stop racing on `environ`, and `config`'s three path resolvers read it behind `#[cfg(test)]`; `parse::materialisation_root` returns a per-thread root behind the same attribute. A dependency is compiled without `cfg(test)` whatever the crate depending on it is doing, so both seams would have evaluated to their production branch the moment the files stopped belonging to the root crate: every `TestDataDir` in the tree would have pointed at the real `$HOME`, and nothing would have failed to compile.

The fix is a feature, `#[cfg(any(test, feature = "test-support"))]`, turned on by a second entry for the same crate in the depending package's `[dev-dependencies]`. Resolver v2 (edition 2021 and later) does not unify a dev-dependency's features into a build that is not building dev targets, so this is exactly equivalent to what the attribute did, including that the shipped binary leaves the code out. Verify it rather than trust it: `cargo build -v` must show the dependency compiled with no `--cfg feature="test-support"` and `cargo test -v` must show it with one.

The general rule for any crate split: before the move, grep the moving files for `#[cfg(test)]` on anything that is *not* a `mod tests`, because every one of those is a seam whose meaning the boundary changes in silence.

## A glob re-export of a split module is shadowed by the half that stayed

The split-module shape P5-U10a established is `pub use mp_core::<module>::*;` at the top of the root crate's half, and it works for a flat module.
It does not work when the module is a directory and one of its *files* is what split: `src/contacts/mod.rs` keeps a private `mod extractor;` beside `pub use mp_core::contacts::*;`, the glob re-exports `mp_core`'s `extractor` module into the same namespace, and the private one shadows it.
Rust calls that `hidden_glob_reexports` and warns, and the item the root half wanted (`mp_core::contacts::extractor::observe`) stops being reachable as `crate::contacts::extractor::observe`.

Name the re-exports one by one instead, leaving the split file out of the list, and have the root half import from `mp_core::contacts::extractor::…` explicitly (#0126, P5-U10b).

## Splitting a module moves its clippy warnings, and can remove one

`clippy::items_after_test_module` fires on the file, not on the item, so moving the two functions that sat after `src/draft.rs`'s `mod tests` into a new file where they sit above its `mod tests` removed the warning.
The clippy baseline went 38 -> 37 with nothing silenced.
A warning that disappears from a move is worth identifying before reporting the count, because "the number went down" and "a lint stopped being checked" look identical in a summary line.

## A 0444 file has to be chmodded after it is written, and the mode belongs to the caller

`message.materialise_markdown` writes the rendition `$EDITOR` opens read-only (#0075, #0126).
`write_handle` set the directory to 0700 and wrote the file, and the obvious place for the mode looked like the `fs::write` call: it is not, because `set_permissions` before the write makes the file unwritable and the write then fails with `Permission denied` on a file the same process just created.
Write, stat for the length, then chmod.

The mode is also not the family's. Two of the four materialisers hand out bytes a client may copy anywhere and the third is deliberately unwritable, so `write_handle` takes the mode as an argument rather than deriving it from `HandleKind`: a `match` inside the writer would put the reason (which is #0075's, about editors, not about handles) in the file that knows least about it.

## A future that holds a `Store` across an `.await` cannot be `tokio::spawn`ed

`rusqlite::Connection` is `Send` and not `Sync`, so a `Store` alive across a suspension point makes the whole future non-`Send` and `tokio::spawn` refuses it, with an error that names the future's type and not the line.
The daemon's server search (#0126) reads the store once per mailbox to resolve hits by `Message-ID`, between two network calls that are both awaited.
The fix is scoping rather than `spawn_blocking`: open the store, resolve and publish inside one synchronous function, and let the `Store` drop before returning to the loop that awaits.
`Event::publish` is synchronous, which is what makes that possible; a streaming operation whose publish were async would have to hand the rows out of the scope instead.

## An operation's streamed events need an id on the payload, not a client-side generation counter

The TUI's search overlay tells a stale result from a live one with a generation counter it bumps on every submit, which works when the result arrives as one message the client itself posted.
It does not survive the move to streamed events: a `state.event` carries the daemon's revision and whatever the kind's payload holds, and nothing on it knows about a counter the client invented.
`message.server_hit` therefore carries `{operation_id, hit}` and the client remembers the id the call answered with (#0126).
The general shape: when a per-call client-side sequence number becomes a daemon-side stream, the discriminator has to move onto the wire, and the operation id is already there for it.

## A helper whose last step refreshes an index also creates the store it indexes into

`draft::create_draft_from_source` ends with `store::drafts::refresh_account`, which opens the account's store through `Store::open` (not `open_store`), and SQLite creates a database file that is not there.
So the innocuous-looking "build the draft the way `mp reply` does" call hands an account that has never synced a store, which turns the read family's `-32006` into empty answers for every later call about it (the rule P5-U10 fixed).
`draft.create_from_message` (#0126) builds with `create_reply_draft_from` / `create_forward_draft_from` and mints the id inline instead, which is what `draft.create` had already been doing for the same reason.

`message.search_server`'s hit resolution was the same defect one review later: `Stream::land` opened the account's store with `Store::open` to attach a stored row to a server hit, and that method's gate is `syncable_account`, which admits an account that has never synced because a sync is what gives one a store.
The rule, with no exception in the tree: a daemon method that *resolves against* a store opens it with `open_store`, which answers `None` for a file that is not there, and only a method whose gate is `ready_account` (which probes the file first) may use `Store::open`.

The general shape: a daemon method that may legitimately serve an account with no store has to be read to its last statement, because the store-creating call is rarely the one the method looks like it is making.
The pin is cheap and worth writing: call the method against the storeless account and assert `account.list` still reports it `blocked`.

## The test that has to move is the one that links something, not the one about the subject

Relocating a subtree into a crate of its own splits its tests, and the split is not by what they are about: it is by what each one has to link.
`src/tui/` carried 467 tests, and the brief for moving them named three suites; what the compiler named was 165, in every module that reached the store, the ingest path or the daemon's `Dispatcher` (#0126, P5-U10e).
Three of those modules were *halves* of a file - a `mod tests` whose first twenty rows are pure and whose last seventeen seed a store - so "which files move" is the wrong question too.

Find them before the move rather than during it: grep the subtree for the modules the new crate will not be able to name, over test code as well as production code, because the two allow-lists that measure a boundary usually scan production only and will read zero while a thousand lines of tests still link the engine.

## Insta derives a snapshot's file name from the module path, crate name included

Moving a module that asserts snapshots renames every one of its `.snap` files, because the file name is `<module_path with :: as __>__<name>.snap` and the first segment is the crate.
`git mv src/tui crates/mp-tui/src` therefore also means `git mv mailypoppins__tui__ui__golden_frames__X.snap mp_tui__ui__golden_frames__X.snap`, eighteen times (#0126, P5-U10f).
Do it in the same commit, with the contents untouched and the `source:` header corrected, and check `fd -e new` afterwards: a snapshot insta cannot find is a snapshot it offers to create, so the failure mode is a green run that has silently re-approved every frame.

## A crate boundary refuses a dependency, not a module of one the crate still needs

`clients/tui` cannot reach `crate::store::` because its manifest names no `mailypoppins`: that is the whole of the proof for the eleven engine modules, and no scan is needed for it.
It is not the proof for `secrets` and `oauth2`, which moved into the shared `mp-core` five units earlier and which the TUI crate *does* link (#0126, P5-U10f).
A textual allow-list that kept naming them read as coverage it did not have, because it scanned for `crate::` and they are spelled `mp_core::` now.

When a shared crate holds both halves of a boundary, say which half is which and gate the engine half by its real spelling, over the whole dependent crate including its tests.

## clap skips a subcommand's `conflicts_with` for a global flag written before the subcommand

`--all-accounts` carries `conflicts_with = "account"`, and `mp sync --all-accounts -A work` is refused as it should be, but `mp -A work sync --all-accounts` was accepted.
clap checks a subcommand's conflicts against that subcommand's own matches, and a global argument written before the subcommand is propagated into them only after the check has run.
`refuse_all_accounts_with_selector` in `src/main.rs` therefore repeats the refusal after parsing, in clap's own error shape, for `mp sync`, `mp draft send-approved` and `mp util gc`.
A conflict between a local flag and a global one needs a test for each spelling, since the declarative one only covers the order the author happened to type.

## A tick's clone of the runtime keeps the engine lock after the table's clone is dropped

A config reload stopped a changed account by removing its `Arc<AccountRuntime>` from the table and started the replacement straight after, and the replacement came up `blocked` on its own engine lock.
A tick in flight holds its own clone of the `Arc`, so dropping the table's clone releases nothing: the flock lives until the last clone goes, which is when that tick ends.
`stop_account` in `src/daemon/config.rs` now retires the runtime first, which refuses any further tick and waits (bounded by `RETIRE_BOUND`) for the one in flight, and only then drops it off the reactor and starts the replacement.
Where a resource's lifetime is an `Arc`'s, "remove it from the table" is not "release it"; count the clones before promising the caller the lock is free.

## A settled shutdown can beat the event queue in `select!`

In `serve_connection` (`src/daemon/server.rs`) the connection closes once the shutdown has settled, writing out its outbound buffer first, while events reach that buffer through a separate `queue.ready()` arm.
`tokio::select!` picks among ready arms at random, so the `settled` arm could win while `daemon.shutting_down` was still in the queue, and the client saw the socket close without ever being told why.
The settled arm now moves everything still queued into the outbound buffer before it starts the drain, so the last frames do not depend on which arm the scheduler happened to pick.
Any `select!` whose one arm ends the loop has to take over what the other arms would still have delivered.

## RFC 2047 decoding can put a newline into a header value

An encoded-word such as `=?UTF-8?Q?a=0Ab?=` decodes to a string with a literal newline in it, so a decoded `Subject:` or display name is not a single line even though the raw header was.
Interpolated into a reply or forward draft's frontmatter, that newline ends the YAML scalar early and lets the sender write frontmatter keys of their own.
Every header-derived scalar in `crates/mp-core/src/draft.rs` therefore goes through `yaml_dq_escape`, which writes a double-quoted YAML string and escapes the other control characters, U+0085 and the line and paragraph separators as well as `\n`, `\r` and `\t`.
Treat a decoded header as arbitrary text, never as a line.

## Stopping a watcher does not close its IDLE connection

A config reload that changes an account retires the old runtime, and its watcher task stops at once, mid-round included, so it no longer triggers ticks.
The IDLE round itself runs through `off_thread` (`src/daemon/runtime/account.rs`) on a plain OS thread driving its own runtime, and dropping the awaiting task does not cancel that thread: the old connection stays open until the round ends, up to `IDLE_ROUND_SECS` (300 s, `src/daemon/runtime/watcher.rs`), and its outcome is discarded.
For those minutes the server sees two IDLE connections for the account, the old one and the replacement's.
Cancelling a future that waits on `off_thread` stops the waiting, not the work; say "stops triggering" rather than "closes" unless the thread itself is told to stop.

## The TUI's daemon door flattens an RPC error to a string

`Session::call` and `QueryHandle::call` in `clients/tui/src/session.rs` hand back `anyhow` errors built from `ClientError`'s `Display`, so the JSON-RPC code (`-32602` for an unknown operation id) is only a substring of the message by the time TUI code sees it.
The #0121 re-query therefore drops an await on any `operation.status` failure rather than matching on the code: an await nothing can settle is a spinner that never stops, which is worse than a lost result line.

## An email carries its font on every element or it carries it nowhere

A message used to set its font twice, in a `<head><style>` block and as an inline
`style` on one wrapper `<div>`, and let it inherit from there. Apple Mail's
reading pane broke that in a body mixing paragraphs and a bullet list (#0127): it
kept the wrapper's `font-size` for the `<ul>`, fell back to its own default for
every `<p>`, and applied the wrapper's `line-height` nowhere, so the bullets came
out a quarter larger than the prose. Outlook rendered the same bytes uniformly.

Do not go looking for the rule that breaks it. The mangling is not reproducible
outside Mail: `qlmanage -t -s 1200 msg.html -o .` renders the message through
WebKit headlessly, and it lays the message out uniformly as-is, with the doctype
removed (quirks mode), and inside a document carrying Mail's own stylesheet from
`/System/Library/PrivateFrameworks/MailUI.framework/Versions/A/Resources/MUIWebDocument.css`.
Mail's own prefs are behind TCC, so the container plist and the `WebKitDeveloperExtras`
key that would open the Web Inspector are unreadable from a terminal without Full
Disk Access. What is measurable is the render: band-scanning the screenshot for
rows of dark pixels gives the line pitch per block, and the pitch ratio gives the
font ratio without needing the DOM.

The fix is to stop depending on inheritance. `inline_element_styles` (`src/send.rs`)
stamps the style block's declarations onto each element pulldown-cmark emits.
Three details it has to get right: an existing `style` attribute is extended, not
replaced, because pulldown-cmark writes `text-align` on aligned table cells and
that declaration has to stay last so it still wins; `<pre>` and `<code>` take the
size and line height only, or a code block loses the client's monospace family;
and the stamping runs on the Markdown-derived fragments only, after the
quote-marker split, so the marker still matches the raw `<!-- mp:quote -->` comment
and the quoted original of a reply keeps the sender's styling byte for byte. In
the fallback branch the `<blockquote>` string replacement runs before the
stamping, or the rewritten `<blockquote style="...">` no longer matches it.

Tag scanning is naive: a `>` inside an attribute value ends the tag early. That
only misfires on raw HTML hand-written in a draft body, where the surrounding
`<blockquote>` replacement was already just as naive.

Units matter separately: `12pt` and `16px` compute to the same size, but `pt` is
mangled by more clients, so the default is `px`.

## A default changed after the `pre-daemon` tag has to be named in a parity row

The parity rows compare the build under test byte for byte with the oracle built from `pre-daemon`, and the oracle prints its own defaults.
Moving `font_size` from `12pt` to `16px` (#0127) therefore broke `mp config show` and every draft preview row, whose settings block prints the font.
The fix is the one the ports already use in `tests/support/admin_fixture.rs`: write the current default into the fixture's `config.toml`, which leaves the build under test reading the same value and takes the deliberate change out of the comparison.
`pin_font_size` in `tests/support/parity.rs` does it per slice rather than in `read_fixture::CONFIG`, because several suites prepend their own `[email]` table for `send_hold_secs` and TOML refuses a second one.

## A queued mutation waits for whatever drains the queue, so something has to schedule that

The TUI's five mutations send `settle: false`: the daemon commits the row change and a `pending_ops` row in one transaction and answers without touching the server.
Until #0133 the only thing that drained that queue was a sync tick (`run_tick_with_drains`: drain, sync, drain), and nothing scheduled a tick after a local mutation: ticks came from a manual `sync.quick`/`sync.full`, the TUI's startup auto-fetch, or the watcher seeing INBOX change on the server, and a queued archive has not changed the server, so the watcher never fired for it.
An archive therefore stayed local, on screen as done, until the user synced by hand or unrelated mail arrived; nothing failed and nothing logged, which is why it went unnoticed.
The fix is a trailing-debounced drain on the account runtime (`src/daemon/runtime/drainer.rs`), 1.5 s after the account's last `settle: false` call, sharing the tick's turn so it never runs beside one.
When a change is made durable by queueing it, ask what drains the queue and what triggers that, and check that the trigger fires for this change: "the next tick drains it" is only true if a next tick is coming.

## `Ok(None)` from a guarded drain means two things, and a retrier has to tell them apart

`pending_ops::resume_account` returned `Ok(None)` both when no row was owed and when the engine gate was refused, because every caller before #0133 only reported, and either way it drained nothing.
The debounced drainer is the first caller that has to act on the difference: a clean queue is done, a refused turn left ops owed that nothing else is about to drain.
The runtime's `turn` does not cover every guarded pass in the process (the post-send outbox drain and a guarded `mp sync --mailbox` take the gate without it), so the refusal is reachable, and it was silent: the drain counted as clean.
The fix is `resume_account_or_busy` returning `Resume::{NothingQueued, Busy, Drained}`, with a bounded, doubling retry on `Busy`; the old entry points fold it back into the `Option`.
When an API collapses "nothing to do" and "could not do it" into one value, check every new caller that retries or schedules against it.

## A schedule measured from the last tick needs a floor of its own

The scheduler (#0134) waits until the last completed tick plus the interval, so that a manual sync or a watcher tick pushes the scheduled one back.
Only a tick that ran a body moves that record: a refused one (a blocked or retiring runtime) moves nothing, and a scheduler that only read the record would find its deadline still in the past and fire again at once, forever.
The scheduler therefore also remembers when it last fired and waits an interval from the later of the two.
When a timer is re-armed from a fact that the fired action is supposed to update, check what happens when the action fails to update it.

## A dated log file is not a rotating one

`init_logging` opened `mailypoppins-<date>.log` once, at process start, and nothing ever deleted a log file.
The daemon runs for weeks, so it kept appending to the file of the day it started (the home server's `2026-09-11` file was still growing on the 23rd), and `latest_log_file`, which picks the newest name, pointed `mp daemon logs` and `sf` at a CLI call's file instead of the daemon's.
The volume came from a dependency: the logger ran at `DEBUG` for every target, and html5ever writes a `DEBUG` line per token of every message it renders, which was over 95 % of a 1.7 GB day.
`crates/mp-core/src/logfile.rs` now rolls on the UTC date and at 20 MB, prunes the directory to 200 MB on every open, and keeps `DEBUG` only for the workspace's own crate targets.
The writer rolls only between records: `simplelog` writes a record in several `write` calls, so it tracks whether the last byte was a newline.
When a process's lifetime can outrun the name its output file was given, the name has to be re-evaluated on write, not on open.
Two things went wrong on the first run of it.
`tests/cli_help_snapshot.rs` ran `mp --help` with no `MAILYPOPPINS_DATA_DIR`, so every run had been appending to the developer's real log, and with pruning in `init_logging` a dozen of those processes pruned the real directory at once.
They raced, and a process that found the oldest file already deleted did not subtract it, so it kept deleting newer files until only the current one was left: `delete_oldest` now counts `NotFound` as deleted, and the snapshot test sets a temporary data dir.
Any test that execs `mp` needs its own data dir, even for `--help`, because `init_logging` runs before argument parsing.

## A regex that finds HTML tags disagrees with the tokenizer on malformed quoting

`strip_meta_refresh` found `<meta>` tags with `<meta\b(?:[^>"']|"[^"]*"|'[^']*')*>`, which reads every quote as opening a quoted value.
The HTML tokenizer only opens a quoted value at the very start of a value; inside an attribute name or an unquoted value a quote is an ordinary character.
So `<meta content=0;url=https://evil.example/?a"b http-equiv=refresh>` matched nothing (the lone quote has no partner) and survived, while a browser honours the refresh, and CSP does not govern meta refresh.
`crates/mp-core/src/parse.rs` now walks each tag with the tokenizer's states (`scan_meta_attrs`) and examines every `<meta` occurrence, since a scanner that skipped past a "tag" that was really comment text would hide the live tag after it.
Examining every occurrence makes overlapping unclosed tags quadratic, so scans are memoized by attribute-start position, where two scans that reach the same byte are in the same state.
When a sanitizer has to agree with a browser about where a tag ends, follow the tokenizer's state machine, and test it with the malformed input the tokenizer tolerates rather than with well-formed markup.

## Only the topmost `Authentication-Results` is the receiving server's

A mail hook that runs a command with the user's rights has to know who sent the message, and `From:` is whatever the sender typed (#0135).
The receiving server records its DKIM, SPF and DMARC verdicts in an `Authentication-Results` header, but the header is an ordinary header: a sender can write one claiming `mx.google.com; dkim=pass` for any domain, and a forwarder adds its own.
What the sender cannot do is put a header *above* the receiving server's, which prepends its own on acceptance, so `src/daemon/hooks/auth.rs` reads the topmost `Authentication-Results` and nothing below it, and trusts it only when it carries the configured authserv-id.
That rule has one precondition: the named server must stamp every message it accepts (Gmail does), because on a server that stamps nothing the topmost header is the sender's.
The pass also has to be for exactly the `From:` domain: DMARC's relaxed alignment would let any subdomain's mail server vouch for the parent domain's addresses.
And it has to be DKIM unless the hook opts into SPF: `evoqs.com`'s SPF record includes `spf.protection.outlook.com` and `mx.ovh.com`, and `hines.com`'s includes Salesforce, ExactTarget and Squarespace, so an SPF pass for those domains is available to every customer of those platforms, while a DKIM pass needs the domain's own key.
When a message header is evidence, ask who can write it and where in the header block they can put it.

## `rustfmt` on a test file formats the whole `mod support` tree

`rustfmt --edition 2021 tests/daemon_hooks.rs` also rewrote `tests/support/parity.rs`, because `mod support;` pulls the shared test support modules into the file's module tree and rustfmt formats every module it reaches.
When the tree was not rustfmt-clean, formatting one new test file therefore produced an unrelated diff in a file other suites own; since PERSO-222 the tree is clean and CI checks it, so `cargo fmt --all` touches only what a change left unformatted.

## `current_exe()` is resolved on Linux and spawned-as on macOS

Linux answers `std::env::current_exe()` from `/proc/self/exe`, which has every symlink resolved; macOS answers with the path the process was spawned by.
The service unit and plist bake `current_exe()` unresolved on purpose (a Homebrew `mp`'s canonical path is a Cellar directory the next `brew upgrade` deletes), so when a symlink sits on the binary's path the file carries the spawned spelling on macOS and the resolved one on Linux.
The `/var/tmp` target directories `AGENTS.md` asks for hit exactly that on the Mac, where `/var` is a symlink to `/private/var`.
A test that pins a path taken from `current_exe()` must compare canonical forms: `tests/daemon_service.rs` reads every written file through `written`, which maps the spawned spelling of `CARGO_BIN_EXE_mp` to its canonical form inside a quoted value or a `<string>` only, so a path naming any other binary still fails.

## Tauri's CSP nonce switches `'unsafe-inline'` off

When the built `index.html` carries an inline `<style>` (a pre-paint background, say), Tauri adds a `'nonce-…'` source to `style-src` at load time.
A browser that sees a nonce or a hash in a directive ignores `'unsafe-inline'` in it, for `<style>` elements and for `style` attributes alike, so every inline style React and Base UI set (popover positioning among them) is blocked.
`clients/desktop/src-tauri/tauri.conf.json` sets `dangerousDisableAssetCspModification: ["style-src"]` to keep the policy as written; `script-src` is still hashed.

## A window with `on_navigation` has to be built in `setup`, not in `tauri.conf.json`

`on_navigation` and `on_new_window` exist only on `WebviewWindowBuilder`, so the desktop client builds its `main` window in `setup`.
The config's `app.windows` must then be `[]`: a config window labelled `main` is created first, and the builder fails on the duplicate label at startup rather than at build time.

## `mp_client::session::Connector::open` cannot fail, so a GUI connects twice

`Connector.open` returns a `Connection`, never an error, because the binary's version ends the process with exit 4.
A GUI has to show a screen instead, so `clients/desktop/src-tauri/src/session.rs` first runs the whole connect-or-start sequence on a throwaway runtime and only hands `Session::connect` a connector (which retries plain handshakes) once a daemon has answered.
The cost is one extra handshake per launch; the alternative, an `open` that loops for ever, leaves a failed start as a spinner.
The connector's own `open` still retries, but only for 25 s (`connector::OPEN_DEADLINE`), under `Session::connect`'s 30 s ceiling: an `open` that outlives the ceiling keeps its thread retrying every 2 s for ever, because the thread only notices the dropped call channel after a handshake succeeds, and every retry adds one more.
Past the deadline it hands back a connection whose peer already hung up, and `run_daemon` drops the `Session`, which ends the thread.

## A session call's refusal code survives only as text

`Session::call_within` flattens `ClientError::Rpc` into `"{method}: the daemon refused the call: {message} ({code})"` before it crosses the call channel.
The desktop client reads the code back off the trailing parenthesis (`error::rpc_code`) to tell `-32602` from `-32004` or `-32005`; a typed error on the session's channel would remove that parsing.

## A CSP hidden in the doctype outruns the daemon's tag

`inject_csp_meta` (`crates/mp-core/src/parse.rs`) inserts its tag after the doctype's first `>` (ahead of the doctype for a mail past the stripping's pass limit), and its stripping regex matches only `http-equiv` before `content`.
A sender who writes `<!doctype html <meta content="default-src 'none'; report-uri https://t.example/r" http-equiv=Content-Security-Policy>` keeps that string, and it lands ahead of the daemon's tag; the browser reads it as part of the doctype, so the document itself is safe.
A reader that copies "the first CSP meta" into a response header is not: a header may carry `report-uri`, a meta may not, and every blocked remote image becomes a violation report to the sender.
The desktop reader (`clients/desktop/src-tauri/src/reader.rs`) therefore sends its own policy as the header and never a value taken from the message: `mp_core::parse::csp_policy(false)`, the strict text, or `message_csp(nonce, remote_images)` when the bridge is in, which is `csp_policy` under the `remote_images` the daemon's rendition answer names (strict when the answer names none) plus a fresh nonce as the only script source.
Fixture row 1006 carries the trick.

## TypeScript 6 no longer loads `@types/node` on its own

TypeScript 6 defaults `types` to `[]`, so an installed `@types/node` stops being global: `tsc` fails on `node:fs` and `process` in a test file even though vitest runs it happily.
The desktop client's two tests that read files (`src/app/colour-guard.test.ts`, `src/design/contrast.test.ts`) open with `/// <reference types="node" />` rather than adding `node` to the app's `types`, which would let app code reach Node APIs a webview does not have.
Under vitest's jsdom environment `new URL("..", import.meta.url)` is jsdom's `URL` and `fileURLToPath` rejects it ("The URL must be of scheme file"), so those tests resolve paths from `process.cwd()`.

## shadcn's mobile breakpoint and Tailwind's `md` are both 768 px

The inset sidebar renders as an off-screen `Sheet` below `useIsMobile`'s breakpoint and hides its desktop container below Tailwind's `md`, both 768 px by default.
The desktop shell's medium layout starts at 760 px, so between 760 and 767 the icon rail vanished; `src/hooks/use-mobile.ts` and `--breakpoint-md` in `src/index.css` both move to 760 px, the value `src/app/layout.ts` uses.

## A native menu accelerator takes the key before the webview

A menu item's key equivalent is handled by AppKit ahead of the page, so an accelerator on a key the web keymap also owns either fires twice (Cmd+B, which shadcn's sidebar binds) or, for a bare key like `z`, stops the user typing it into a field.
`clients/desktop/src-tauri/src/menu.rs` gives its items no accelerators; they emit a `menu` event and the frontend runs the same action as the key.

## Screenshots of the desktop window without assistive access

`osascript` cannot resize another app's window without the Accessibility permission (`-1719`), so the medium and narrow layouts are opened with `MP_DESKTOP_WINDOW_SIZE=950x800` or `600x820`.
`screencapture -l <id>` needs the CGWindowID, which a four-line Swift script over `CGWindowListCopyWindowInfo` prints (filter on owner `mp-desktop` and title `mailypoppins`); window titles come back empty for other apps without Screen Recording permission, the owner name does not.

## A click inside the reader frame cannot be scripted, but the guard can still be probed

The reader frame is cross-origin to the app and runs no script but the app's bridge, which clicks nothing, so no page script can click a link in it, and on a Mac where the terminal lacks the Accessibility permission (`AXIsProcessTrusted()` false) neither System Events nor posted `CGEvent`s reach the window.
What does work, without touching `src/`, is a probe module injected by a throwaway Vite config (`transformIndexHtml`, served through `/@fs/`) and run with `pnpm tauri dev --config '{"build":{"beforeDevCommand":"pnpm exec vite --config <probe config>"}}'`.
It drives the keymap with dispatched `keydown` events, navigates the reader frame from its parent, and reports by creating hidden subframes on `https://probe.invalid/<step>?…`: `on_navigation` refuses each and logs it, so the Rust log is an ordered transcript.
`window.open` from the app document with no user gesture still reaches `on_new_window` in WKWebView (macOS 26.6) and returns `null`.
The run and what it could not cover are in `clients/desktop/docs/reader.md`.

## A server search's first hits can overtake its start answer

`Session::start_operation` holds the pump lock across the `message.search_server` call and registers the id before it returns, so hits are never dropped in Rust; but the Channel message carrying a hit and the `invoke` answer carrying the id travel separately, and the hit can reach the webview first.
The desktop reducer holds server signals that arrive while the start is in flight (`search.early`) and replays those of the answered id (`src/app/search.ts`, `serverStarted`).

## ts-rs's own export tests read the environment and default to `bigint`

`#[ts(export)]` generates one test per type that builds its `Config` from `TS_RS_LARGE_INT` and `TS_RS_EXPORT_DIR`, so a plain `cargo test` writes `u64` fields as `bigint` into `./bindings` unless the environment says otherwise, and `serde_json` hands those fields to JavaScript as a `number`.
The bindings are exported instead by one explicit test per crate (`crates/mp-protocol/tests/ts_bindings.rs`, `clients/desktop/src-tauri/src/ts_bindings.rs`) through `Config::new().with_large_int("number").with_out_dir(..)`, which needs no shell variable and no `.cargo/config.toml` entry.
A derived type exports to `<TsName>.ts` whether or not it carries `#[ts(export)]`, so two Rust types with one name (`state::OutboxCounts`, `send::OutboxCounts`) merge into one file; one of them takes `#[ts(rename = ..)]`.
ts-rs also leaves a trailing space after each opening `{`, which the export test trims so the committed files pass `git diff --check`.

## A message mutation publishes no event of its own, and a flag change none at all

`server.rs` drops a command's `revision` and `affected` resources after dispatch (its comment still says no command exists yet), so `message.archive`, `delete`, `move`, `set_read` and `set_flag` answer their caller and publish nothing.
What other clients hear comes from the drainer 1.5 s after the account's last mutation: one `state.invalidate` with scope `{"query": "counts"}` per mailbox whose `(total, unread)` moved, and a `mutations.rolled_back` when the server refused something.
A `set_flag` moves no count, so no other client learns about a star until it re-reads the list; a client that shows flags from events alone shows a stale star.
The desktop fixture (`clients/desktop/src-tauri/src/fixture.rs`) publishes the same way, so the GUI is built against what the daemon actually sends.

## The GUI's list generation needs an overlay of the pending rows next to it

The TUI's `mailbox_load_generation` drops a list read that started before an optimistic removal, and the desktop's `listGen` does the same (`clients/desktop/src/app/pending.ts`).
In the GUI that alone still lets a row come back: a batch sends one daemon call per row, so a read that starts after the optimistic apply can reach the store before the daemon has committed the later rows, and its generation is current.
Every list answer is therefore laid under `pending` as well, which hides a row still leaving and shows a pending flag at its new value until the command answers.
A refused batch also has to put its rows back in the reverse order they left: each saved index was taken after the batch's earlier rows had gone, so restoring in the original order shifts every later row by one.

## A message row id is unique only within one account's store

Each account has its own SQLite store, and `messages.id` is that store's autoincrement, so two accounts reuse the same ids.
`find_by_id` in the daemon looks the id up in the store of the account the call names and has no account filter beyond that, so `message.delete` with `account: "work"` and a row id read from home's list acts on work's row of that id if one exists.
The desktop fixture happens to scope row ids to their account and refuses the mismatch, which a live daemon does not; the GUI keeps each row id paired with the account it was listed from and never relies on that refusal (`clients/desktop/docs/rust-layer.md`, Mutations).

## A key typed right after a desktop dialog opens can miss it

Base UI moves focus into a dialog a tick after the dialog is in the DOM, so a test that finds the dialog and types at once sends the first keys to the page, where the keymap ignores them because an overlay is open.
The desktop's move picker puts `autoFocus` on its input, and the archive and delete confirmation reads `y`, `n` and Enter on the window, so neither depends on that tick (`clients/desktop/src/components/mutations`).
A test that types into another dialog waits for the input to have focus first.
cmdk's `Command.Input` also sets `aria-labelledby` to its own label, which overrides an `aria-label` passed to it, so a test finds that input by its `combobox` role alone.

## The desktop fixture JSON has two readers

`clients/desktop/src/fixture/backend.ts` imports `clients/desktop/fixtures/*.json` as the wire shapes they hold (`drafts.json` as a `DraftListing` per account), beside the Rust fixture that compiles them in.
Reshaping one for the Rust side alone broke 74 vitest tests at once, so data only the Rust fixture needs goes into a file of its own (`draft-bodies.json`, `signatures.json`).

## A Tab onto a Base UI focus guard moves focus a frame later

Base UI's focus trap puts a guard on each side of a modal, and a guard that takes focus sends it back into the dialog with `requestAnimationFrame` (`enqueueFocus` in `@base-ui/react/floating-ui-react`).
A test that Tabs round a dialog and reads `document.activeElement` right after each `user.tab()` races that frame: in a loaded suite the frame lands between two Tabs, the next Tab starts from the first control, and the loop never sees it take focus.
The desktop's wizard test waits for focus to settle inside the dialog after every Tab, cycles until the first control comes round, and records every `focusin` outside the dialog (`clients/desktop/src/components/shell/a11y.test.tsx`).

## A draft that does not parse is addressed by its stem, and two lookups know it

A file whose frontmatter does not parse has no `id:`, so `draft.list` reports it as a skip and every client names it by its file stem.
`resolve` in `src/daemon/methods/draft.rs` scans only the drafts that parse, so a method that takes such a stem needs a fallback of its own.
`draft.approve` and the send path fall back to the watcher's `resolve` and answer `-32010` with the diagnostics; `draft.discard` falls back to the skips of the same fresh scan `draft.list` answers from, because the watcher's inventory settles a poll and a debounce after the file appears.
Its answer keeps the shape the desktop's `DraftDiscarded` decodes, with `status: "invalid"`, the word the desktop's skipped rows and the `draft.invalid` event already use.

## Ghostty on macOS starts no terminal from its binary, and Alacritty's binary may be killed

`/Applications/Ghostty.app/Contents/MacOS/ghostty -e nvim` refuses on macOS: its `--help` says launching the terminal from the CLI is not supported there, and `+new-window` is not supported on the platform either.
The desktop's editor wrapper starts it as `open -na /Applications/Ghostty.app --args -e <editor> <path>` instead, which Ghostty's help names (`clients/desktop/src-tauri/src/editor.rs`, `terminal_template`).
On the development Mac `alacritty --help` and `--version` die with SIGKILL (exit 137), so its `-e` form comes from Alacritty's documentation and was not checked against the binary.
Terminal.app takes the editor through `osascript` with the words as `argv`, so neither the editor's arguments nor the draft's path is ever spliced into AppleScript text.
`do script` runs the words in the user's login shell, and AppleScript's `quoted form of` is POSIX quoting, which fish reads differently: fish takes `\'` and `\\` as escapes even inside single quotes, so `'/d/a\'\'';echo INJECTED;#'` ends the word early and runs `echo INJECTED`.
The script quotes each word itself so that no backslash ever sits inside single quotes: it splits on `\`, turns each piece's `'` into `'\''`, joins the pieces with `'\\'` and wraps the whole in `'…'`, which sh, bash, zsh and fish read as the same literal word.
Applying the backslash pass after `quoted form of` instead breaks a plain `it's`, whose `'\''` already holds a backslash outside the quotes.

## One Tauri channel carries raw and JSON frames, in order

A `Channel<InvokeResponseBody>` takes `Raw` and `Json` messages mixed on the same channel (tauri 2.12, `src/ipc/channel.rs`, `channel_on`).
Rust numbers every message with one counter whatever its body, and `@tauri-apps/api`'s `Channel` holds a message back until every lower index has run, so a JSON exit sent after the last raw output arrives after it.
A raw message under 1 KiB travels through `webview.eval` as a JSON number array turned into an `ArrayBuffer`, and anything larger through a `fetch` of the IPC protocol, which answers an `ArrayBuffer` too; a JSON message under 8 KiB is evaluated as an object literal.
The two roads finish out of order, which is what the index fixes, and why the desktop's terminal (`clients/desktop/src-tauri/src/terminal.rs`) needs no tag byte on its frames.

## `portable-pty` reports a signal by name and kills without checking for a reaped child

`portable_pty::ExitStatus::signal()` is the `strsignal` text ("Hangup: 1" on macOS), not a number; on Unix the child behind `Box<dyn Child>` is a `std::process::Child`, so the desktop's terminal coerces it to `&mut dyn Child`, downcasts it, and reads `ExitStatusExt::signal()`.
`Child::kill` sends SIGHUP, waits up to 200 ms, then SIGKILL, and it calls `kill(pid)` even when the child was already reaped, which could signal a recycled pid; the terminal asks `try_wait` first under the same lock the pump reaps with.
A PTY's reads end only when every holder of the slave closes it, so the slave is dropped right after the spawn, and a child whose grandchild keeps the terminal open is reaped by polling while the output is quiet.

## A window's `CloseRequested` is prevented when the webview listens for it

tauri 2.12 calls `prevent_close()` itself on `CloseRequested` when the webview has a `tauri://close-requested` listener (`src/manager/window.rs`), and the webview then decides whether to destroy the window.
A Rust hook that cleans up on `CloseRequested` would therefore act on a close the user may still cancel; the desktop kills its terminal children on `WindowEvent::Destroyed` and `RunEvent::Exit` instead.

## A PTY master blocks a write after about 1 KiB once the child stops reading in raw mode

On macOS a child in raw mode (`stty raw`, as Neovim runs) that reads nothing lets the master take 1022 bytes, and the next `write` blocks; in canonical mode the line discipline discards the excess instead, so a test with a plain `sleep` never sees the block.
A command that wrote to the master on the async runtime would park a worker per keystroke until the runtime stalls, so the desktop's terminal queues input to one writer thread per session (`clients/desktop/src-tauri/src/terminal.rs`, `spawn_writer`); once the child is killed the blocked write fails and the thread ends.
A write after the slave side closed fails with `EIO`, which can land between the child's exit and the exit frame, so a failed write is dropped and logged rather than answered as an error.

## An app started from Finder has no locale in its environment

launchd gives a Finder-launched app no `LANG`, `LC_ALL` or `LC_CTYPE`, and a child inherits that: Neovim picks UTF-8 itself, but `/usr/bin/vim` falls back to latin1 and splits an umlaut on `x` or `r`.
The desktop's terminal sets `LANG` on the child when the app has none of the three, taking the login shell's `LANG` from the same `$SHELL -lc` call that reads `PATH`, else `en_US.UTF-8`.

## The desktop terminal pane: StrictMode, realms, `@theme inline` and the colour guard

React's StrictMode mounts, unmounts and mounts every effect in a dev build, so a pane that spawns its PTY in the effect spawns twice and leaves two Neovims on one draft.
`TerminalPane.tsx` spawns from a `setTimeout(0)` that the cleanup cancels; `requestAnimationFrame` would do the same but never fires while WKWebView has the window occluded.
An `ArrayBuffer` made by Node's `TextEncoder` in a vitest jsdom test is not `instanceof` the global `ArrayBuffer`, so a frame check written with `instanceof` alone drops every frame in the tests; `src/lib/terminal.ts` also accepts the `[object ArrayBuffer]` tag.
Tailwind 4's `@theme inline` emits no CSS variable for its entries, so `getPropertyValue("--font-mono")` is empty in the built app; the pane reads the computed `font-family` of an element carrying `font-mono`.
The colour guard's hex pattern also matches a ticket reference such as `#0130` in a comment under `src/components` or `src/app`; write `ticket 0130` there.

## A webview that listens for the window's close owns the close, and needs `core:window:allow-destroy`

`@tauri-apps/api` 2.12's `onCloseRequested` wraps the handler: once the handler resolves, the wrapper calls `destroy()` unless the handler called `event.preventDefault()` (`window.js`), and tauri prevents the native close itself as soon as any `tauri://close-requested` listener exists.
So a handler that does nothing still closes the window, but only through `destroy()`, which `core:default` does not grant: without `core:window:allow-destroy` in the capability, registering the listener makes the window impossible to close.
`preventDefault` must be called before the handler resolves; the desktop calls it synchronously when an embedded editor runs, asks in its own dialog, and calls `destroy()` itself after killing the editors (`clients/desktop/src/app/compose.ts`, `useCloseGuard`).

## An embedded terminal must outlive every remount of the shell around it

The terminal pane spawns its editor on mount and loses its buffer on unmount, so it cannot live inside the reader pane: a full-pane view, the narrow layout's sidebar, a zoom and the connecting screen of a daemon restart all unmount the reader, and a remount would start a second Neovim on the same draft.
The desktop mounts every pane once under `AppShell` and lays the shown one `position: fixed` over a slot the reader renders (`clients/desktop/src/components/compose/TerminalHost.tsx`); each pane is keyed by its draft and a spawn counter, so only Reopen remounts one.
The owner kills the child in the pane's unmount cleanup only once the spawn has answered, which is also what keeps StrictMode's mount, unmount, mount from killing anything: the first mount's spawn never started.

## A test mock of `@/lib/tauri` must not import a module that imports `@/lib/tauri`

`vi.mock("@/lib/tauri", () => import("@/test/tauri-mock"))` resolves the mock through the module graph, so a mock that imports, even indirectly, a module importing `@/lib/tauri` waits on itself and vitest hangs with no error until the run times out.
The terminal fake routed frames through `frameRouter` from `src/lib/terminal.ts`, which imports Tauri; the router now lives in the Tauri-free `src/lib/terminal-frames.ts`, and the fake takes only types from `terminal.ts`.

## WKWebView does not repeat a held key on macOS until press-and-hold is off

macOS's press-and-hold accent popup (`ApplePressAndHoldEnabled`, on by default) swallows key repeat for every key in a WKWebView, so a held `j` moves once in the desktop's list and in the embedded Neovim alike; VS Code users know the same fix as `defaults write com.microsoft.VSCode ApplePressAndHoldEnabled -bool false`.
The desktop registers `false` with `NSUserDefaults.standardUserDefaults().registerDefaults(...)` at the top of `run()`, before the window exists (`clients/desktop/src-tauri/src/lib.rs`, `key_repeat`); the registration domain is searched last, so a value the user wrote for the bundle id, or into the global domain with `defaults write -g`, still wins.
`objc2-foundation` came into the tree through tao and wry; the desktop names it as a direct macOS dependency at the locked version with only the features it uses.

## lazy.nvim drops a runtime path added with `--cmd`, and Vim refuses `@` group names

The desktop starts Neovim with its own colorscheme (`clients/desktop/src-tauri/src/terminal.rs`, `Launch::dressed`): `--cmd "set runtimepath^=<dir>"` runs before the user's config, `-c` after the config and after the first file loads.
With a lazy.nvim config the `--cmd` prepend alone fails with `E185: Cannot find color scheme`: `require("lazy").setup()` resets `'runtimepath'` (`performance.rtp.reset`, on by default), so the same `set runtimepath^=<dir>` goes in again as the first `-c`, and `'runtimepath'` drops the duplicate when no reset happened.
`--clean` skips the user's config and so hides the reset; check against the real config: `nvim --headless --cmd ... -c ... -c 'lua io.stdout:write(vim.g.colors_name)' -c 'qa!' file.md`.
`\$` in a `:set runtimepath^=` value does not stop the expansion of `$HOME` in Neovim 0.12 or Vim 9.1 (the backslash goes, then the variable expands), and a literal `$`, `'` or backtick that reaches 'runtimepath' fails the runtime search with E79, so such a directory cannot be put on the runtime path at all.
A colorscheme shared by Vim and Neovim guards its tree-sitter groups (`@markup.heading`, `@property`) with `has('nvim')`: Vim refuses `@` and `.` in a group name, while an unknown plain name such as `WinSeparator` is just created.
After `:highlight clear` Neovim restores its own default scheme, whose groups carry explicit `Nvim*` colours (`@variable`, `OkMsg`); dump `:highlight` after loading and look for colours outside the tokens.
Under `tauri dev`, `app.path().resource_dir()` is the executable's directory (`target/debug`), where tauri-build copies `bundle.resources` on each build; the map form `{"resources/nvim/": "nvim/"}` lands it at `<resource dir>/nvim` there and in the bundle alike.
tauri-utils (`platform::resource_dir_from`) takes the executable's directory only when its parent or grandparent is named exactly `target`: with `CARGO_TARGET_DIR=/var/tmp/mp-x-target` it falls through to the bundle's `../Resources` and fails, although the files were copied, so a debug build of the desktop falls back to the source tree's `resources/nvim`.

## cmdk's `aria-activedescendant` ignores a controlled `value`

cmdk 1.1 updates the store's `selectedItemId`, which its `Command.List` and `Command.Input` render as `aria-activedescendant`, only through its own `setState("value")`: its keys, a pointer move and a click.
A controlled `value` prop sets the selected row (`aria-selected` follows) but leaves `selectedItemId` behind, and cmdk overwrites any `id` passed to a list or an item with its own `useId`.
A field outside the `Command` that drives the selection itself (`clients/desktop/src/components/compose/RecipientsInput.tsx`) reads the list's id and the `[cmdk-item][aria-selected="true"]` row's id from the DOM through a `MutationObserver` and sets them on the input.
A click on a row would also blur that field, since cmdk's root is focusable (`tabIndex=-1`): the panel prevents `mousedown`.

## `bundle.externalBin` in tauri.conf.json makes every cargo build need the sidecar

tauri-build (2.7) copies each `bundle.externalBin` entry, suffixed with the target triple, next to the compiled executable on every build of the crate, `cargo test`, `cargo clippy` and `tauri dev` included, and fails the build when `binaries/mp-<triple>` is missing.
So the entry lives in `clients/desktop/src-tauri/tauri.bundle.conf.json`, merged only by `pnpm bundle` (`tauri build --config <file>`), and a checkout builds and tests without a staged `mp`.
The bundler drops the triple: `binaries/mp-aarch64-apple-darwin` becomes `mailypoppins.app/Contents/MacOS/mp`, beside the main executable `mp-desktop`, which is where `connector.rs` looks first.
`tauri build --config '{"version":"X"}'` sets `CFBundleShortVersionString` and the DMG's name (`mailypoppins_X_aarch64.dmg`, `_x64` for Intel) but not the crate's `CARGO_PKG_VERSION`, which stays the `mp-desktop` crate's `0.1.0`, so whatever reports the app's version (`version_info`, the GUI's `initialize`, the updater) reads `package_info().version`.
## A refusal's `data` survives the session only as `mp_client::session::Refused`

`mp_client::session` used to flatten every daemon refusal into its text before the answer crossed the call channel, so a `-32010` `draft_invalid` reached the desktop without the `draft.invalid` payload the daemon had put in `data`, and the Tauri layer rebuilt it from a `draft.list` read (#0131).
A blocking call's error now wraps `mp_client::session::Refused`, whose `Display` is the old text byte for byte, so `GuiError::from_call` and every `rpc_code` read stay as they were; `mp_client::session::refusal(&error)` reads the typed `RpcError` back.
A fake that should look like the daemon (the desktop fixture's `refused`) has to build that same type: an `anyhow!` with the right text classifies correctly and still carries no `data`.
A command that wants the payload reads it before turning the error into a `GuiError`, which keeps only the text.
## `operation.cancel` settles an operation; only a worker that checks its token before its commit point stops

The registry's `cancel` (`src/daemon/operations.rs`) shuts the token, marks the operation `cancelled` and publishes the finish before it answers, whatever the worker is doing.
A worker that never reads `handle.token` keeps going and its later result is dropped as an invalid transition: until 2026-10-13 `contact.rebuild`, `calendar.rsvp` and `send.invite` were such workers, so a cancelled rebuild still wrote its index and a cancelled RSVP or invitation could still go out.
They now call `commit_point(method, &token)` (`src/daemon/state/mod.rs`) right before the cache write or the SMTP submission, and the rebuild's walk checks the token every 256 rows; `MAILYPOPPINS_DAEMON_FAKE_COMMIT_HOLD=<dir>` holds a worker at that point so a test can cancel it deterministically.
Since PERSO-127 `sync.quick` and `sync.full` ask a `crate::sync::Stop` built over their token before the fetch, before every body chunk and before each mailbox's ingest; the engine runs on its own thread, so the hook holds it through `commit_point_blocking` at `StopPoint::Mailbox(1)`, and a `<method>.returned` marker tells a test the worker has finished publishing.
Since PERSO-133 a cancelled sync calls `publish_changed_counts` before its `returned` marker; a test that wants to see that event first waits for the runtime's startup drain (`[drainer] published <account>`, written after the drain's own publish), which would otherwise announce the same counts and hide a missing publish.
Only a cancel that lands between `commit_point` returning true and the write still loses the race, which is why the desktop's Cancel keeps its "stopped waiting" wording (`clients/desktop/docs/rust-layer.md`, "Cancelling").

## `simplelog` writes one record in a dozen `write` calls

`WriteLogger` formats a record straight into the writer: `time`'s `format_into` makes one call per timestamp component, then level, target and message follow separately.
Every `mp` process (CLI, TUI, daemon) appends to the same dated log file, so a passthrough writer let records from two processes interleave mid-timestamp, and a test that read the log and wrote it back glued its fixture line into a half-written daemon record about once in eighty runs under load.
`RotatingLog` (`crates/mp-core/src/logfile.rs`) now holds the record and emits it in one `O_APPEND` write on flush, which `CrateLevels::log` calls after every record; a test that appends a fixture line to a live log uses one `O_APPEND` write too, never a read-and-rewrite.

## `tauri-plugin-dialog` carries `tauri-plugin-fs` without granting it anything

`tauri-plugin-dialog` 2.8 pulls `tauri-plugin-fs` in as a dependency and adds a picked path to the fs scope, but with no `fs:` permission in the capability the webview can read nothing through it; only `dialog:allow-open` is granted.

## A whole-mailbox `message.list` is spent building the `Value`, not reading or parsing

At 50 000 rows the method takes about 156 ms: 41 for the SQLite read, about 10 for building the rows, and the rest, about 105, for building and dropping a `serde_json::Value` object of fifteen keys per row.
The same borrowed rows serialised straight to bytes take 31.5 ms, so a further cut has to skip the tree, which `Outcome::result: Value` does not allow today (`docs/baselines/message-list-unbounded.md`).
The answer is also bigger than it looks: about 488 bytes a row, so a mailbox past about 34 000 rows is over the 16 MiB `MAX_RESPONSE_BYTES` and the daemon answers `frame_too_large` instead of a listing.
Moving such a read onto `spawn_blocking` has to resolve `store_path` before the hop and hand the worker a path: a fixture's data root is a thread-local (see "The data-root override is thread-local" above), and a query fixture's runtime does not re-install it on the blocking pool the way a command fixture's does.
`message.list_stream` (#0138) skips the tree without touching `Outcome`: its answer is the small head, and the rows leave through the connection's row sink as frames the producer builds as bytes, a hand-written envelope around each borrowed `WireRow` written with `serde_json::to_writer`.
With sorted keys those bytes equal `frame::encode` of the same notification as a `Value`, which is what lets a test compare them.
At 50 000 rows the read plus every chunk costs 111 ms on the home server where `message.list` plus its encode costs 534; the tree now lives on the client, whose line decoder still yields a `Value` per chunk (174 to 184 ms to decode the stream there).

## A generation that restarts per key makes an old answer outrank the fresh ones

The desktop's message list is one `Loadable` slot whose `gen` counts invalidations and whose `loadedGen` is the generation the shown answer was asked at; `listAnswerIsStale` drops an answer with `gen < loadedGen`, so of two reads the older never replaces the newer.
`retarget` used to give a newly selected mailbox a fresh `emptyLoadable()`, restarting `gen` at 1, so the count was only monotonic within one visit (PERSO-80).
A read asked at gen 5 before leaving the inbox, landing after coming back (key matches again, gen restarted), set `loadedGen` to 5; every later read, asked at 1, 2, 3, 4 after a `sync.completed` had ingested new mail, then counted as older and was dropped, while `dropListAnswer` walked `gen` up until it equalled 5 and the list settled as fresh on the pre-switch answer, without the new mail.
A generation used to rank answers has to be monotonic for the slot, not per key: `retarget` now starts the new key at `s.messages.gen + 1`, which also keeps the loader's in-flight tag `messages:<key>@<gen>` from being reused.
Pinned by `reducer.test.ts` "shows a tick's mail when a read from before leaving the mailbox lands after coming back"; the end-to-end path from a `sync.completed` to the new row is pinned in `events.test.tsx` "new mail from a watcher tick".

## An all-day invitation is dates, and its stated end is not its `DTEND`

An all-day `VEVENT` carries no instant: `DTSTART;VALUE=DATE:20261224` has no timezone, so modelling it as two UTC midnights (what `InviteSpec` did before #0140) sends a timed 00:00 to 00:00 block, which Google Calendar puts in the timed grid and never in the all-day row.
`InviteSpec.span` is an `EventSpan` enum for that reason, and the all-day arm keeps `NaiveDate`s down to `Event::starts(NaiveDate)`, which is what makes the `icalendar` crate emit `VALUE=DATE`.
The second trap is the end: a person says "24 December to 8 January" and means the 8th inclusive, while RFC 5545 §3.6.1 makes an all-day `DTEND` exclusive.
`EventSpan::AllDay` stores the inclusive `last` the user typed and adds the day only when the `VEVENT` is built (`dtend_date`), so the preview, the validation (`last >= first`, a single day being `first == last`) and the error messages all speak in the user's terms.
The receive side reads the exclusive end back as `2027-01-09T00:00:00`, and the TUI and desktop event cards print it as stored, so an all-day range shows one day too many there, inbound and outbound alike.

## A sent invitation's copy carries two `invite.ics` blobs

`build_invite_mime_body` puts the ICS in the inline `text/calendar; method=REQUEST` part and again in an `application/ics` attachment, and ingest lifts both to the sidecar name, so the sent copy's row has two `invite.ics` blobs where a received Outlook or Google invitation has one.
`read::list_invites` joins on the blob, so it yields that row twice: the agenda does not notice, since it dedups by UID, but `reconcile_account`'s `invites_seen` counts every sent invitation twice, and any new consumer of `list_invites` has to dedup by row (`tests/imip_integration.rs`, `an_all_day_update_replaces_the_timed_original_on_the_agenda`).

## A deadline around `Connection::call` closes the connection it was racing

`Connection::call` sets `in_flight` between its write and its answer, so a `tokio::time::timeout` that drops the call's future leaves the flag set and the next call on that connection answers `ClientError::Closed`.
The session thread's streamed listing (#0138) therefore never races its opening `message.list_stream` call against the caller's deadline; it races only the collection loop, where `next_notification` is cancellation-safe.
Giving up on a stream is an `operation.cancel` sent as an ordinary call, then reading on, discarding that id's `message.rows`, until its `operation.finished` arrives, bounded by `STREAM_SETTLE_GRACE` for a connection that never bootstrapped and so receives no finish at all.

## `every_ts_type_is_listed` runs only under `--features ts`

`crates/mp-protocol/tests/ts_bindings.rs` is `#![cfg(feature = "ts")]`, so the plain `cargo test --workspace` that CI runs compiles it to zero tests, and a wire type that derives `ts_rs::TS` without being listed in `export_into` goes unnoticed.
Before #0138, `DraftAttachment`, `DraftAttachments` and `SignatureListing` were in that state, and `cargo test -p mp-protocol --features ts` failed on `every_ts_type_is_listed`.
Run that command after touching any type in `crates/mp-protocol/src/`, and `pnpm gen:types` in `clients/desktop` when it reports stale bindings.

## In vitest's jsdom, a child frame's `parent` is not the test's `window`, and `postMessage` carries no `source`

`bridge.test.ts` (desktop) runs the reader bridge in a jsdom `<iframe>`, and the first version spied on `window.postMessage` and dispatched messages with `source: window`: nothing happened, because `frame.contentWindow.parent === window` is false under vitest, whose global `window` mirrors jsdom's rather than being it.
Spy on `frame.contentWindow.parent.postMessage` and pass that object as `source` instead.
jsdom's own `postMessage` fires the `message` event with no `source` at all (a TODO in its `Window.js`), so a listener that checks `e.source`, as the reader's does, can only be tested with a hand-built `MessageEvent` whose `source` is set; a child frame's scripts do run, since vitest sets `runScripts: "dangerously"`.

## A CSP hash source admits an external script too

Under CSP Level 3 `script-src 'sha256-<h>'` admits an inline script whose text hashes to `<h>`, and also `<script src="https://…" integrity="sha256-<h>">`: the browser fetches the URL and runs the body only if it matches, but the request has gone out.
The desktop reader first admitted its bridge by hash, and the bridge's text is public, so any sender could have made the reader frame request one URL of their choice.
It now draws a nonce per response (`fresh_nonce` in `clients/desktop/src-tauri/src/reader.rs`) and puts the same value in the header, the replaced meta and the bridge's `nonce` attribute; a nonce the sender cannot know when writing the message admits nothing they write.

## The updater's `requireSignedVersion` depends on the Tauri CLI that signed the archive

`tauri-plugin-updater` 2.13 can refuse an archive whose minisign trusted comment names another version than `latest.json` (`requireSignedVersion` in `plugins.updater`), which stops a tampered manifest from pairing a new version number with an old, validly signed archive.
The version only gets into the trusted comment when the CLI that signed it writes it: `@tauri-apps/cli` 2.12.0 does on every `tauri build` (its `signer sign --app-version` help says so), and an archive signed by an older CLI carries `timestamp:` and `file:` only, which the flag then refuses outright.
So the flag is safe for mailypoppins because the first signed release is built with the locked CLI 2.12.0; downgrading `@tauri-apps/cli` below the version that binds it would break every update (#0139, `plugins/updater/src/updater.rs`, `verify_signed_version`).
The manifest's `signature` is the `.sig` file's content, which the plugin base64-decodes, so the `desktop-manifest` job trims trailing whitespace from it; a `jq --rawfile` of a file ending in a newline would otherwise carry `\n` into the field.

## A daemon test that waits for readiness events can receive a health check between them

The diagnostics ledger starts every check at `ok`, and each account runtime that reports runs `diagnostics.refresh()`, so in a two-account sandbox the refresh after alpha's readiness can publish a `diagnostic.check_changed` (`store_open`, or an account that came up blocked) before beta's `account.state_changed`.
An account still opening no longer warns within `OPENING_GRACE` (2026-10-22), so the case first seen here, beta announced as a warning while it opened, is gone, but the interleaving remains.
It only shows under load (a full `cargo test --workspace`), which is how `the_snapshot_of_a_converged_daemon_still_has_the_documented_shape` failed once before v0.11.0.
A test that counts readiness events off the `state.event` stream skips `diagnostic.check_changed` rather than asserting the next event's kind.

## CI checks out one commit, so a test that needs a tag needs `fetch-depth: 0`

`actions/checkout` fetches only the pushed commit by default, with no history and no tags, so the parity tests' oracle build (`git archive pre-daemon`) failed with `not a valid object name: pre-daemon` and turned every CI run red from 2026-09-14 to 2026-10-08 while the same tests passed on the Mac.
`.github/workflows/ci.yml` now checks out with `fetch-depth: 0`; building the oracle takes a CI run from about 2 to about 8 minutes.
Figure: `docs/figures/ci-parity-oracle.tex`.

## A failed `bundle_dmg.sh` leaves its scratch image mounted and tauri prints no reason

When the DMG step of `pnpm bundle` fails, tauri reports only `error running bundle_dmg.sh`; the script's own output, including the Finder-prettifying AppleScript that is its usual point of failure, shows only with `tauri build --verbose`.
The failed run leaves `bundle/macos/rw.<pid>.mailypoppins_<version>_<arch>.dmg` attached at `/Volumes/dmg.<random>` (visible in `hdiutil info`).
Detaching it (`hdiutil detach /dev/diskN`) and rerunning with `pnpm bundle -- --bundles dmg --verbose` reuses the cached cargo build and either succeeds or prints the real error; on 2026-10-09 the 0.11.0 bundle succeeded on that retry.

## A per-method fast path in `mp-client` needs no `raw_value`, only the daemon's canonical frame prefix

The typed `message.rows` decode (PERSO-106) checks that a frame starts with the exact prefix the daemon writes and decodes the rows straight into typed rows; any other frame takes the normal decode through a `Value`.
This works without serde_json's `raw_value` feature because the daemon's hand-built `message.rows` frame is byte-identical to the standard encoding.
A frame with that prefix is always a canonical `message.rows` frame.

## A daemon a CLI can both self-spawn and run under systemd must start through the supervisor once a unit is installed

A socket stop of a `Restart=on-failure` unit exits 0 and leaves the unit inactive, and a detached respawn then lives outside the unit, so systemd reports `mailypoppins.service` dead even though mail flows (PERSO-109).
`mp daemon start` and `restart` therefore route through `systemctl --user start` or `launchctl` when the installed file is this data directory's and runs this `mp`.
The route also needs a reachable user manager (`$XDG_RUNTIME_DIR/systemd/private` is a socket), since a `systemctl` binary alone proves nothing under WSL, in a container or from cron.

## The TUI's copy fails on every headless host over ssh, and OSC 52 is acknowledged by nothing

arboard needs an X11 or Wayland display, so every copy over ssh to a headless host failed with "Failed to access clipboard" (PERSO-113).
OSC 52 is the only remote clipboard path, and the terminal never answers it, so the status line shows the copied text for the user to check.
Write the sequence through `terminal.backend_mut()` and flush it; a second stdout handle interleaves with ratatui's own writes.

## A Tauri `Channel` stops delivering for good once its `onmessage` handler throws

The JS side's message counter never advances past the message whose handler threw, so every later message waits behind it forever.
In Tauri 2 without the `tracing` feature, `Channel::send` fails only on a JSON error or once the event loop is gone, so the Rust side never learns the window stopped listening.

## A test hook that fakes a state change has to be its only writer

`MAILYPOPPINS_DAEMON_FAKE_READY_AFTER_MS` dates from when the daemon started no runtimes.
After P5-U8 the real runtime also reported `blocked` in a sandbox with no store, so the hook's guarantee quietly stopped holding and the bootstrap tests flaked under load.
When a fake and a real producer can commit the same fact, turn the real one off under the fake.
A daemon test that bootstraps right after the socket comes up must also read past the reports its snapshot still owes (accounts shown `opening`) rather than poll `daemon.status`, since the runtime table is filled before the change is committed.

## A macOS window without a title bar keeps its decorations and hides its buttons

`decorations(false)` makes a borderless window: macOS draws its corners square, and the predefined Close Window, Minimize, Zoom and Full Screen menu items only press title bar buttons it no longer has, so they beep and do nothing (PERSO-97).
`title_bar_style(TitleBarStyle::Overlay)` with `hidden_title(true)` keeps a titled window with rounded corners, native resize and working predefined items; the traffic lights are then hidden with AppKit's `standardWindowButton(…).setHidden(true)`, since Tauri does not expose tao's `with_titlebar_buttons_hidden`.
Hide them again after every resize: leaving full screen lays the title bar out afresh.

## A Tauri drag region stops at clickable children

`data-tauri-drag-region="deep"` drags from a whole area but not from its buttons, inputs, links or focusable elements unless they carry the attribute too.
The bare attribute drags only when the element itself is clicked.
Dragging needs the `core:window:allow-start-dragging` permission, which `core:default` does not include.

## A client learns what `message.search` refuses from `to_fts`, not from the error text

`message.search` refuses `to:`, `cc:` and `message-id:`, an OR group with a date or attachment term, and an OR group mixing `filename:` with another term as -32602 because the local index cannot answer them; `filename:` alone is answered from `message_blobs.filename` (PERSO-130).
A client finds that out with `mp_core::search::to_fts` before the call and sends the query to the server instead.
The daemon's server search ignores the query's own `in:`, so the client turns `in:` into the `mailboxes` param, as the TUI does.
Base UI dialogs move focus to their first field a moment after opening, so a test waits for focus before typing.

## A TUI key that moves focus into a pane must check the pane is drawn

Under 80 columns the split draws no body pane, so `Enter` moved focus into a pane the user could not see.
A focus move has to zoom the target pane whenever the current width hides it.

## Agents in one checkout share a cargo target dir; agents in different worktrees must not

Twenty agents each building in their own `CARGO_TARGET_DIR` filled the Mac's 460 GB disk with trees of 5 to 17 GB each.
Agents working in the same checkout share one target dir, which cargo's build lock makes safe, and the batch deletes it when it is done.
Two worktrees cannot share one: cargo hashes workspace crates relative to the workspace root, so both write the same artifact names, one build overwrites the other mid-run (it surfaces as "function not found" for code that is in the tree), tests run the other tree's binaries and insta writes `.snap.new` into the other tree.
A worktree builds into its own in-tree `target/`; on the Mac the Worktrunk setup hook clones the main checkout's by APFS reflink (copy-on-write, seconds), so dependencies stay warm and only the tree's own crates rebuild.

## A file the desktop opens in an editor has to read the draft's route, not the external editor's resolver

`editor::open_on` wraps a terminal editor in a new terminal window, which is right for `config.toml` and the log but not for a file the user reads in the app: the message's Markdown rendition (PERSO-92) went to a new Ghostty window while drafts ran in the embedded pane.
A file that should behave like a draft asks `editor_setting_get` for the route and, on `embedded`, opens through `terminal_spawn` and the `state.compose` session machinery, which only labels a session by `account` and `id`.
A non-draft session takes an id with a `/` (`message/<row_id>`), which no draft file name can hold, so it cannot collide with a real draft's key.

## A sequence number that keys a React effect must never go back

The desktop's search effect starts each run once per `mode:seq` (a `useRef` guard), and every new search took `seq` from the shown search, so after Escape the next local search got `seq` 1 again, matched the guard, and never started: the list spun forever (PERSO-115).
A counter that identifies runs across their lifetime lives beside the state it numbers (`state.searchSeq`), not inside the object that gets cleared, or a late answer of an ended run can also land on the new one.

## A hover-paused timer belongs to the element it times

`useWindDown` keeps whether the pointer rests on its element in React state, and the element only clears it on `pointerleave`.
Called from a component that outlives the element (the always-mounted `StatusRegion`, or `UpdateToast` while it renders null), the flag would stay true after the element is dismissed under the pointer, and the next notice would never time out (PERSO-82).
The hook goes into a component rendered only while its element shows (`NoticeLine`, `UpdateCard`), so the flag ends with it.

## Testing Library's `waitFor` hangs under vitest fake timers

With `vi.useFakeTimers()` in force, `waitFor` and the `find*` queries poll on a `setTimeout` that never fires, so the test times out at 20 s and the leaked fake timers then break the tests after it.
Wait for what needs waiting with real timers first, or flush with `await act(() => vi.advanceTimersByTimeAsync(n))` and query synchronously; restore with `vi.useRealTimers()` in a `finally` or an `afterEach`.

## `every_ts_type_is_listed` only runs under `--features ts`

`crates/mp-protocol/tests/ts_bindings.rs` gates `every_ts_type_is_listed` behind the `ts` feature, so `cargo test --workspace` never runs it and it drifted to 74 types counted against 71 listed without anyone noticing (seen while adding `ServerSearchSettled`, PERSO-131).
Run `cargo test -p mp-protocol --features ts --test ts_bindings` after adding a `#[ts(export)]` type.

## SQLite folds ASCII case only

`LIKE`, `lower()` and `NOCASE` ignore ASCII case and nothing else, so a case-insensitive match on user text needs a function registered on every connection: `mp_fold` (`src/store/mod.rs`, registered in `apply_pragmas` so the read pool and every reopen carry it), with the needle folded by the same Rust function (PERSO-134).
FTS5's default `unicode61` tokenizer already folds Unicode case and strips accents, so text search is looser than `filename:`, which keeps accents significant.

## Asserting what a TUI key asked the daemon

A TUI key handler reads its door off `app.session`, so the recording `Fixture` in `src/tui_tests/actions.rs`, which only sees `dispatch()`, cannot see its calls; use `TestDaemon::recording_session(log)` to assert the methods a key sent (PERSO-136).

## lettre typed headers fold and encode, they do not inject

`HeaderValue::new` folds at spaces and RFC 2047-encodes any word containing CR or LF, so an id read from a draft or the store cannot inject a header through lettre's `InReplyTo`/`References`; dedupe and order the ids yourself, lettre does not (PERSO-137).

## A draft preview frame needs no cache-busting URL

`DraftPreview` drops its loaded record when the row key changes, which unmounts the frame, and the remount fetches `mpmsg://.../drafts/<id>` again since the response is `no-store` (PERSO-136).

## A `thread_id IS NOT NULL` inside an `IN` subquery walks the whole account

SQLite reads it as a range over `messages_thread` and walks every threaded row of the account; pin the mailbox walk with `INDEXED BY messages_list`, which fails at prepare time rather than falling back if the index is ever missing (PERSO-138).

## Equalities on `account` and `mailbox` beat a `Message-ID` lookup in the planner's eyes

Asked `message_id = ? AND account = ? AND mailbox = ?`, SQLite picks `messages_list` for its two-column prefix over the one-column `messages_message_id`, so each probe walks the mailbox; the twins probe of a 10 000-row page of a 50 000-row mailbox then took minutes (`tests/daemon_conversations_cap.rs` timed out), and `INDEXED BY messages_message_id` brought it back to noise (PERSO-244).

## The grouped listing's cost was in the per-thread member reads

On 50 000 one-message conversations reading every conversation's members through `messages_thread` cost 60 ms of SQL against the flat walk's 19 ms, and an extra index alone changed nothing because that query still fetched every member row.
What paid off was skipping the member read for a conversation of one: the flat walk asks, through an index-only `EXISTS` on `messages_thread_mailbox (account, thread_id, mailbox)`, whether the row has another member, and only shared conversations go to the second statement; what is left of the cost is the encode, about 812 bytes a row with two dates formatted (PERSO-138).

## Merging two statements' rows in Rust was slower than reading twice

Holding the rows of one statement to merge them with a second statement's rows lost to reading them twice: the fold walked 50 000 rows decoded 100 ms earlier and out of the cache, 44 ms against a fold that streams as the rows arrive (PERSO-138).

## The daemon publishes no `message.row`

Message changes reach clients only as a `counts`-scope `state.invalidate` of `mailbox:<account>/<mailbox>`, plus `draft.changed`, `state.remove` and `sync.completed` (`Event::from_change`, `src/daemon/state/events.rs`); a client that cannot fold row deltas in place, as the conversation list cannot, re-reads on the counts invalidate of any of the account's mailboxes, coalesced to one read in flight and one owed (PERSO-138).
`mp_client::queries::MessageRowDelta` decoded a `message.row` replace that no protocol constant named until 2026-10-22, when the variant and the TUI's fold of it went; a delta is now only a `state.remove` of a message or a list-scope `state.invalidate`, both in `DOMAIN_KINDS`.

## `message.list_conversations` needs a row sink in process

The method refuses an in-process call with no row sink; `TestDaemon` hands it a `RowsSink::channel()` and decodes the frames with `ConversationRowsChunk::from_frame_line` (PERSO-138).

## Only `App::new` reads `tui.json`

`App::new` loads `tui.json` and groups by default; `default_for_tests`, `shell` and `from_bootstrap` start flat with nowhere to write, so a TUI test stays flat unless it calls `set_conversation_mode(true)`, and pointing `list_modes.path` at a temporary config dir (`ConfigDirOverride`) exercises saving without touching the real one.
`tc` re-reads the file before each save and changes only its account, so two TUIs keep each other's choices, and a file that failed to load is never written in that run (PERSO-138).

## A desktop reducer test that loads a flat list needs `flatState()`

`messages_loaded` drops a list whose shape does not match the account's mode, so a test built on `initialState()`, where accounts are grouped, that loads a flat list ends with empty data rather than an error; build it on `flatState()` from `clients/desktop/src/test/prefs.ts` (PERSO-138).

## An expanded conversation member takes its selector off the thread row

`message.thread` rows (`ThreadMessage`) had no `selector`, unlike a `MessageListRow`, so both clients built expanded members with an empty one and `y` on a member copied nothing; the daemon now spells `selector` (and a draft member's `path`) on every thread row, so no client re-implements the selector's percent-encoding (PERSO-138).

## A desktop draft action gated on `draftsShown` misses a conversation's draft member

An expanded conversation selects its draft member with `selection.draft` set while the list is the Inbox, so a gate on `draftsShown(s)` silently drops the key there and `e` fell through to the received-message path, which had no message to open; resolve the draft through `compose.editableDraft`, which takes the id off the conversation cursor and the file from `draft_path`.
Do not gate it on the expansion's `path`: a daemon older than that field (a 0.10 daemon left running under a 0.11 binary) omits it, and the first fix, which required it, did nothing on the Mac while every vitest passed.

## The store lists a body's inline images as attachments

Ingest stores every MIME part with a filename as an `attachment` blob, `cid:`-referenced signature logos (`image001.png`) included, and `message_blobs` keeps no Content-ID, so a consumer that wants only real attachments has to ask the raw message: `materialise_forward_attachments` decodes the parts the HTML references (`parse::cid_referenced_image_contents`, deliberately uncapped, unlike `inline_images`) and drops attachments with the same blob hash. Match by content, never by filename, and keep everything when the row has no raw blob (Graph) or no HTML.

## A socket that accepts a connection is not a daemon that is ready

The kernel queues connections from `bind`/`listen` on, before the daemon writes `daemon.pid` and `daemon.json`, serves a request, or installs its SIGTERM handler, and a SIGTERM in that window kills it with exit -1.
Tests wait for a `daemon.status` round trip through `tests/support/readiness.rs`, as `mp daemon start` does; to reproduce a suspected startup race, put a temporary sleep in the gap instead of rerunning under load (PERSO-142).

## A deliberate output change rewrites the old binary's output in the parity harness

To change a command's output on purpose, rewrite the old binary's output in `tests/support/parity.rs` (see `piped_since_0144`, which follows `pin_font_size`) instead of dropping comparison rows (PERSO-145).

## `script -qec` gives a test a terminal but merges stderr into stdout

A test that runs `mp` under `script -qec` to get a terminal stdout sees stderr in the same stream, so compare only the trailing lines (PERSO-145).

## vitest in a git worktree can use the main checkout's packages through linked entries

Give the worktree a real `node_modules` folder whose entries are links into the main checkout's, not one link to the whole folder, so vite's cache stays in the worktree.

## A thread row carries no recipients or status

`message.thread` rows have no To, Cc or draft status, so a client that shows them for an expanded member fills a message member from the `message.get` its preview already sends, and a draft member from its draft file; `message.thread`'s plain answer stays unchanged (PERSO-146).

## A desktop draft preview re-reads on the file's content version, never on a list reload

A draft preview (the Drafts reader and a conversation's draft member alike) re-reads when a `draft.changed` naming the draft carries a content `version` it has not seen.
Keying it on the list reload counter (`messages.loadedGen`) remounted it into its skeleton and reloaded its HTML frame on every sync tick, account state change or other draft's save, which read as the window blinking (PERSO-272).
Counting events alone is not enough either: when a push lands, the mirror describes the unchanged file again (`set_mirror`, `recommit_path`) and emits a second `draft.changed`.
An approve or a back to draft rewrites the file, so its new version still reaches the member's toolbar (PERSO-146).

## A desktop picker holds its cursor in state, not in DOM focus

A row marked only by keyboard focus is visible only when WKWebView's `:focus-visible` heuristic draws a ring, which on the Mac it did for the last row alone; a picker keeps its cursor in state and styles it through `data-selected`, like the command palette.
A nowrap row inside the `DialogContent` grid widened the column past the dialog's edge until the grid children got `min-w-0` (383d48c).

## A desktop draft key has to reach the editor's exit summary, not only the selection

After `r` or `cn` in the embedded editor, the reader shows the new draft's summary (`composeShown` with no session) while the list cursor stays on the received message, so a draft key that reads only the selection acts on the wrong row; `x` takes `summaryDraft(s)` first.

## `sftp -b` refuses password auth unless BatchMode is turned back off

`sftp -b <file>` sets `BatchMode=yes`, which disables password and keyboard-interactive authentication, so a password-only host (the OVH free hosting behind mailypoppins.com has SFTP but no SSH keys) fails with `Permission denied (publickey,password)` and `No more authentication methods to try`.
Pass `-o BatchMode=no` and feed the password through `SSH_ASKPASS` with `SSH_ASKPASS_REQUIRE=force`; `scripts/deploy-website.sh` does this with a temporary askpass script that reads Proton Pass.

## Graph refuses a `$select` of a derived type's property on a base collection

`/attachments` is a collection of the base `microsoft.graph.attachment`, so `$select=contentBytes` fails with HTTP 400 "Could not find a property named 'contentBytes'" because only `fileAttachment` has it; leave `$select` off `/attachments` (3ac15378).

## `/me/mailFolders/{x}` takes a well-known name or an id, never a display name

A display name such as `Sent Items` in the URL fails with `ErrorInvalidIdMalformed`; resolve it to a well-known name (`sentitems`, `junkemail`) or look the folder up and use its id (60dcdbec).

## A dry run must never open the store for writing

`Store::open` creates the file, and the daemon reads an existing store file as "already synced", so a `mp sync --dry-run` on a new account left an empty store that cancelled its first sync; a dry run of an account with no store reads an in-memory one (b90773f6).

## A runtime for a new account kind sends every tick source through `sync_once`

Manual sync, the watcher and client startup all tick the runtime, so turning one on for Graph sent every trigger into the tick body; check that the tick body supports the account kind before turning its runtime on (4725dbb9).

## A message ingested after a failed attachment fetch is never re-downloaded

Once the store knows a message, later passes skip it, so attachments that failed at ingest stayed missing for good; anything fetched partially needs its own repair path, as Graph attachments got in 0b3a4a91.

## Graph reports `hasAttachments` false for inline-only mail

A message whose only attachments are `cid:` images has `hasAttachments: false`, so check the HTML body for `cid:` before skipping the attachment list (88342da1).

## lettre drops `Bcc:` from the built message unless `keep_bcc()` is set

That suits SMTP, where the envelope carries the Bcc recipients.
A transport that reads the recipients off the headers (Graph MIME `sendMail`, the Gmail API) needs the header put back.
Putting it back on the built bytes keeps the `Message-ID`, which `keep_bcc()` plus a rebuild would change ([src/send.rs](../src/send.rs), `graph_mime`, PERSO-144).

## The OAuth2 tenant only goes into the Microsoft sign-in URLs

The tenant appears in the device-code, token and refresh URLs and nowhere else, so `common` works for a multi-tenant public client from the first sign-in through every refresh.
Only the setup wizards hold the default; the daemon still requires a non-empty client ID and tenant (PERSO-164).

## The daemon's own tasks read credentials with no client call in front of them

Opening the secrets backend on first use covered the methods, and the account runtimes were left out: the IMAP watcher's first round and every scheduled tick call `ImapConfig::load`, which failed with `secrets backend not initialized` until a client call happened to open the backend.
The scheduled tick's error went only into its `sync.completed`, which nobody waits on, so on 2026-10-21 no IMAP account synced for five hours while the log showed nothing but the scheduler ticking every 15 minutes.
The Graph account kept syncing, since its token cache is encrypted with the machine key directly and never goes through the backend.
The daemon now opens the backend in `run` once the configuration loads, and again in `reconcile` for a daemon that started without one; `tick_and_publish` logs a failed background tick ([src/daemon/config.rs](../src/daemon/config.rs), `open_secrets_backend`; [src/daemon/runtime/publish.rs](../src/daemon/runtime/publish.rs)).
Opening at startup exposed a second flaw: the encrypted-file backend read `secrets.enc` once, so a password that `mp config init` or `mp config add-account` stored from their own process stayed invisible to the daemon until a restart.
It now re-reads the file whenever its inode, length or modification time changed, before every read and write ([crates/mp-core/src/secrets.rs](../crates/mp-core/src/secrets.rs), `refresh_locked`).
A background task that needs process-wide state must not rely on a request path having set it up first (PERSO-170).

## A Graph backlog drains by id, and any "more is waiting" signal must require progress (PERSO-172, 2026-10-21)

A Graph quick sync downloads the newest missing messages by id, so a backlog drains one window per pass, and a capped pass never mints a delta token, so the delta cannot hide the backlog.
When a new account shows only the newest few hundred messages, count the ingests per tick in the log before blaming the delta path: the drain was slow (one window per 900 s interval), not stuck.
A message given up on after `MAX_INGEST_ATTEMPTS` never enters `known_message_ids`, so Graph lists it as new on every pass; the fast follow-up therefore requires that the pass stored at least one message, or a window of given-up messages re-downloads forever.

## Graph message search takes one of `$search` or `$filter`, and KQL needs an explicit `AND` (PERSO-173, 2026-10-22)

On `/me/messages` Graph answers `SearchWithOrderBy` to `$orderby` beside `$search` and `SearchWithFilter` to `$filter` beside `$search`, both HTTP 400, so a query cannot be split into a KQL half and an OData half.
A `$filter` beside `$orderby=receivedDateTime desc` must start with `receivedDateTime`, or Graph answers `InefficientFilter` ("The restriction or sort order is too complex"); `from/emailAddress/address eq 'x'` with that sort failed on every call ([list messages](https://learn.microsoft.com/en-us/graph/api/user-list-messages), "Using filter and orderby in the same query").
`mp mail search` therefore sends every match term as one KQL `$search` and keeps `$filter` for the Message-ID lookup alone, which KQL cannot express ([crates/mp-core/src/search.rs](../crates/mp-core/src/search.rs), `to_graph`; [src/graph.rs](../src/graph.rs), `search_url`).
KQL ORs two adjacent restrictions on the same property: `received>=2026-10-14 received<2026-10-15` matched mail from 2026-10-21, while the same terms joined by `AND` matched the one day, so the clauses are always joined with an explicit `AND`.
KQL `from:` matches a display name or any token of the address by prefix (`from:amaz` and `from:update` both find `order-update@amazon.de`), which is closer to the IMAP substring match than OData `eq`, which wants the whole address.
A phrase goes inside the double-quoted `$search` string as `\"two words\"`; `$search` results come back newest first, at most 1000, and need no `ConsistencyLevel: eventual` header, which is for directory objects ([$search](https://learn.microsoft.com/en-us/graph/search-query-parameter)).
The fallback this replaced retried a refused `$search` as `$filter` only, which for a subject or free-text query meant no filter at all, and showed the folder's newest messages as the hits with no error; a refused search is now an error that names the request.
A throwaway cargo example that takes the account's token from `oauth2::load_or_refresh_token` and sends raw GETs is the quickest way to try a parameter shape against a live mailbox before changing the renderer.

## A reply's quote header exists twice, and only the Markdown one goes through a renderer (PERSO-169, 2026-10-22)

A reply or forward draft writes its quote header into the Markdown body and, when the original has HTML, a second time into the companion `.html` file that the send path splices in after the quote marker ([crates/mp-core/src/draft.rs](../crates/mp-core/src/draft.rs), `create_reply_draft_from` and `create_forward_draft_from`).
The Markdown copy is only partly safe: pulldown-cmark reads `<addr@x.com>` as an email autolink and escapes `&`, but any other tag-shaped text (a subject `Q&A <draft>`, a display name `"Ops <team>"`) is raw inline HTML that clients drop, and five consecutive header lines join into one paragraph.
The fix cannot be a Markdown escape in the draft, because the plain part is the draft Markdown as written and a `\<` or a trailing-backslash hard break would show there: `markdown_to_html` instead turns every raw HTML event below the quote marker into text, and the forward header ends its lines with two trailing spaces, which are invisible in the plain part and survive quoted-printable.
The HTML copy is a `format!` straight into markup, so a raw `Name <addr>` became an unknown `<addr>` tag that every client dropped, and the sent attribution read "Name wrote:" while the plain part and a draft without HTML looked right.
Every value interpolated into that HTML goes through `escape_html_text`; a test that reads a sent message should render its HTML part to text (`parse::html_to_plain`) and assert on what a reader sees, since the raw HTML contains the address even when no client will show it.

## Graph threading headers come cheapest as two MAPI properties, and `/messages/delta` refuses them (PERSO-147, 2026-10-22)

`internetMessageHeaders` is returned only when `$select`ed, and then on a folder listing, a `/messages/delta` page and a single GET alike, but it is the whole header block, Received and DKIM lines included: about 9.7 KB a message on a listing page against 0.4 KB without it, measured on the EVOQS inbox.
The two values threading needs are the MAPI properties `PidTagInReplyToId` and `PidTagInternetReferences`, which Graph returns through `$expand=singleValueExtendedProperties($filter=id eq 'String 0x1042' or id eq 'String 0x1039')` for about 90 bytes more than the bare listing; a message without either header comes back with no `singleValueExtendedProperties` key at all, not an empty array.
`/messages/delta` answers that `$expand` with HTTP 400 ("Parsing OData Select and Expand failed: Value cannot be null. (Parameter 'initialState')"), so it goes on the by-id download and the plain folder listing only; `$search` and the `internetMessageId` `$filter` both accept it (measured the same day).
An additive column needs its additive index created after it: `ensure_additive_columns` now runs before `ensure_additive_indexes` in both `schema::create` and `Store::open`, where an index on `messages.conversation_id` would otherwise fail on every older store.

## The golden frames' `fg:selection` tags also catch any slot that shares the selection colour (2026-10-22)

`cell_tags` compares a cell's colour with the active theme's `selection`, `surface` and `error`, so a slot that happens to carry the same RGB is tagged too: under `catppuccin-mocha` the success green equals the selection green, under `mailypoppins` the unread count and code share the selection Pumpkin.
Changing the default theme therefore moves `fg:selection` runs in six golden frames with no UI change; read such a diff as a palette coincidence, check the text rows are untouched, and accept it.

## The website deploy hung on a machine that had never reached the OVH host (2026-10-22)

`scripts/deploy-website.sh` feeds sftp a password through `SSH_ASKPASS`, and the first connection from a new machine also asks to confirm the host key, which the askpass helper does not answer, so the upload sat silent until the tool timed out.
The script now passes `StrictHostKeyChecking=accept-new`: a first connection records the key, and a changed key still fails.

## Graph returns `contentId` without content only when the `$select` qualifies it with its type (PERSO-165, 2026-10-22)

`contentId`, like `contentBytes`, is a property of the derived `fileAttachment` type, and `/me/messages/{id}/attachments?$select=...,contentId` is HTTP 400 ("Could not find a property named 'contentId' on type 'microsoft.graph.attachment'"); the type-cast path segment `/attachments/microsoft.graph.fileAttachment?$select=...` is refused with the same message.
`$select=id,name,isInline,microsoft.graph.fileAttachment/contentId` works: about 1.3 KB a message on the EVOQS inbox against megabytes for the unselected list, which carries every attachment's bytes.
Exchange gives every file attachment a `contentId`, a PDF included, so a content id is no sign of an inline part; what marks one is the HTML body naming it by `cid:` URL.
Graph's `hasAttachments` is false for a message whose only attachments are inline (lesson of 88342da1), so a fix that marks stored attachments cannot reach those rows: they have none, and need their attachment list fetched with content.
A Gmail forward of an Outlook mail can carry an `image007.png` whose content id no longer matches the `cid:image007.png@...` its HTML references; it stays a listed attachment, and nothing renders it inline in any client either.

## Exchange accepts Outlook's reply and forward properties through a Graph PATCH, and the delta cannot read them (PERSO-171, 2026-10-22)

Graph has no answered flag, but `PATCH /me/messages/{id}` with `singleValueExtendedProperties` setting `Integer 0x1081` (`PidTagLastVerbExecuted`, 102 reply, 103 reply all, 104 forward), `SystemTime 0x1082` (`PidTagLastVerbExecutionTime`, an ISO 8601 UTC string) and `Integer 0x1080` (`PidTagIconIndex`, 261 replied, 262 forwarded) returns HTTP 200 on Exchange Online with the `Mail.ReadWrite` scope, and a read-back returns all three unchanged; measured on the EVOQS account.
An integer property's value goes in and comes back as a JSON string (`"102"`), and a message Outlook never replied to carries no `singleValueExtendedProperties` key at all.
The folder listing accepts `$expand=singleValueExtendedProperties($filter=id eq 'Integer 0x1081')` beside `$orderby`, for 1.2 KB more on a 200-message page of 74 KB, and one `$filter` may mix `String` and `Integer` property ids.
`/messages/delta` refuses this `$expand` with the same HTTP 400 as the threading properties, so a delta pass cannot see a reply made in Outlook; only a full enumeration or a download can.
The property holds the last verb alone, so a forward after a reply reads 104, and a sync that let it clear `\Answered` would erase a true reply: the merge only ever adds a history bit.

## A scheduler that measures from the runtime's start never syncs at startup, and its spawn line read like a tick (PERSO-178, 2026-10-22)

The scheduler's spawn line said `[scheduler] ticking <account> after 900s without a sync`, which read in the log as a tick that ran and produced no `daemon_tick`; it was only the announcement, and the first real tick came at start plus 900 s by design (`completed_ticks` starts at the runtime's start).
Both watchers deliberately record only on their first look, so nothing synced at daemon start unless a client asked; IMAP hid it behind IDLE events, a Graph account showed it.
The scheduler now fires `STARTUP_TICK` (10 s) after start while no tick has finished, and logs `ticking` only right before a tick that runs.
"No tick has finished yet" cannot be read from the `watch` value alone: a client's tick that finishes before the scheduler task is first polled makes the record look like the start, which a unit test hit at once, so the runtime keeps its start `Instant` (`AccountRuntime::started`) to compare against.

## A test config with keys the load ignores makes `config_loaded` warn, and `serde_ignored` is blind inside a flattened map (PERSO-118, 2026-10-22)

Since config.toml warns on every key the load ignores, a test config that keeps old secret fields for the redaction tests now turns `config_loaded` amber, so a test that expects a healthy daemon needs a config with only known keys.
`serde_ignored` reports nothing inside a `#[serde(flatten)]` HashMap, which takes every key it is given, so a typo there stays silent.

## The desktop's browser preview finds what jsdom cannot see, and the browser has limits of its own (PERSO-159, 2026-10-22)

vitest runs with `css: false`, so a class that never matches passes every test; the preview in a real browser found three such faults in one pass.
shadcn's `data-selected:` variant matches `data-selected="true"` only, so a row with a bare `data-selected` attribute never painted its cursor; a test has to check the value, not the attribute.
An outline button's `dark:bg-input/30` has the specificity of a bare `aria-pressed:bg-*` and comes later in the CSS, so a pressed style needs a `dark:` twin; the ghost variant had no pressed style at all.
A dev server on plain http over the tailnet is not a secure context: `crypto.randomUUID` and `navigator.clipboard` are missing there.
BrowserOS (neo) key presses do not reach the out-of-process reader frame; a synthetic event sent through `Target.attachToTarget` does.

## cmdk ranks the rows inside a group but never the groups, and the TUI needed cmdk's scorer for parity (2026-10-22)

cmdk 1.1 looks a group up by its React id where it stored its value, so it never reorders groups, and the best match under a later section sat below weaker ones; the desktop palette ungroups its rows while a search runs and names each row's section instead.
The TUI filtered labels by subsequence in keymap order, so the same query and Enter ran another action than the desktop ("Forward" ran Cycle focus forward).
`command_score` in `clients/tui/src/app/keys.rs` ports `command-score` from cmdk's `dist/command-score.mjs`, and its test pins scores computed by that file; after a cmdk upgrade, recompute them from the new file.

## A string scan of `dist/` misses an import of one export of the fixture backend (2026-10-22)

Tree-shaking keeps only what an import uses, so an app module importing one constant from `src/fixture/backend.ts` drops every string `check-bundle.ts` looks for.
`scripts/fixture-guard.ts` is a build-only plugin whose `load` hook throws for any module under `src/fixture/`, which catches it at the import.
Vite 8 warns on an extensionless relative import in `vite.config.ts`, so the config imports `./scripts/fixture-guard.ts` with its extension.

## Two sidebar entries read as selected while another account's outbox was open (2026-10-22)

A mailbox was the current page unless its own account's outbox was open, so opening home's outbox left work's Inbox current; the sidebar cursor's tint, drawn on any cursor row that was not the current page, lit it a second time.
A mailbox is now current only while no outbox is shown, and the cursor is tinted only where it left the selection.

## shadcn's CommandDialog keeps its screen-reader title on the page while closed (2026-10-22)

The generated `CommandDialog` renders its sr-only `DialogHeader` beside `DialogContent`, and Base UI's `Dialog.Title` renders wherever it is placed, so the title and description of a closed palette stayed in the accessibility tree; inside the popup they unmount with it, and the dialog keeps its name.

## ratatui's row highlight paints over every span colour on the cursor row (2026-10-22)

A `Table`'s `row_highlight_style` is applied to the whole row after the cells render, so it paints over each span's own colour on the cursor row; a span colour, like the tint of the user's own mailbox label, shows only off the cursor (PERSO-179).

## The account's address alone missed the user's own Sent copies (2026-10-22)

`own` was first decided on `default_from` alone, and the config names no aliases, so a Sent copy sent from an alias or from a former `default_from` read as someone else's.
The daemon now also counts every member in the `sent` mailbox as the user's own, as `agenda.rs` and the contacts extractor already treat Sent (PERSO-179).

## async_imap returns HEADER.FIELDS data through `Fetch::header()` (2026-10-22)

A `UID FETCH (BODY.PEEK[HEADER.FIELDS (DATE MESSAGE-ID)])` answer is read with `Fetch::header()`, because imap-proto maps `HEADER.FIELDS` to `MessageSection::Header` (PERSO-175).

## A search limit shared across mailboxes needs a stub pass before any download (2026-10-22)

Splitting the limit per mailbox dropped a busy mailbox's newest hits for an idle one's older ones, and asking every mailbox for the whole limit downloaded as many times the answer as there are mailboxes.
The server search now asks each mailbox for its newest N as stubs (key, `Date`, `Message-ID`), merges and cuts them, and downloads only the survivors (PERSO-175).

## A search has no next pass, so the sync's batch download drops hits (2026-10-22)

`GraphClient::fetch_messages_by_ids` skips a throttled or failed message because the next sync finds it new again; reused for a search's second pass, it made hits vanish with nothing said.
`fetch_search_hits` asks again for a throttled id after its `Retry-After`, three requests in all, and hands back every id still missing with why, which the search reports as a failure line (PERSO-175).

## The burst test asserted the daemon commits nothing of its own (2026-10-22)

`a_reading_client_receives_the_whole_burst_in_revision_order` expected only burst events after its bootstrap, but the account runtime starts off the startup path, so its `account.state_changed` and the `diagnostic.check_changed` of the health check it flips can land after `daemon.status` first answers.
On a loaded run they fell between two burst revisions and failed the kind assertion; the test now receives them beside the burst and keeps the no-gap revision check over every event.

## A Graph row has no raw message to export (2026-10-22)

A Graph row is stored with no `raw` blob, so anything that needs the original MIME goes through `message_eml::raw_of_row`, which falls back to Graph's `/me/messages/{id}/$value` and finds the Graph id by `internetMessageId` (PERSO-174).

## lettre refuses 8bit bytes without 8BITMIME before MAIL FROM (2026-10-22)

A forwarded `.eml` goes as an `8bit` `message/rfc822` part, and lettre's `AsyncSmtpConnection::send` refuses a non-ASCII message to a server whose EHLO lacks `8BITMIME` with a client error, before it writes `MAIL FROM`.
The transport exposes no EHLO answer to check first, so `send::submit_through` catches that refusal, swaps the part for base64 `application/octet-stream` (`seven_bit_fallback`, which works on the committed bytes so a resumed outbox row gets it too) and sends again; nothing reached the server, so the retry is the recipient's first submission (PERSO-174).

## A server-only hit's .eml comes from fetch_raw, not from the store (2026-10-22)

A server-search hit with no row has a `Message-ID` and a mailbox, which is all `message_eml::fetch_raw` needs: `message.materialise_eml`'s `hit` address and `draft.forward`'s `source.hit` download the raw copy without ingesting it, so the hit stays a hit and no unread count moves (PERSO-174).

## Homebrew 6 refuses a short-name install from an untrusted tap (2026-10-22)

Since Homebrew 6.0, `brew tap` followed by a short-name `brew install mailypoppins` fails with "Refusing to load formula ... from untrusted tap", because a third-party tap needs explicit trust before Homebrew evaluates its Ruby.
The fully qualified name `sylvainHellin/mailypoppins/mailypoppins` taps the repository and trusts only that formula in one step, so every install instruction uses it; a user who tapped earlier runs `brew trust --formula` on that name once.

## A release workflow rule is testable when it lives in a run: script (2026-10-22)

`tests/release_workflow.rs` reads a step's `run:` script out of `release.yml` with `serde_yaml` and runs it under bash with a stub `gh` on `PATH` that records its arguments, so the test checks the shipped shell for a stable and a prerelease tag (#0139, PERSO-107).
A job-level `if:` has no shell to run, so the test evaluates it with a small matcher for its one expression form, `!contains(github.ref_name, '-')`, which reads it whatever its whitespace and quoting and fails on any form it cannot read.

## The desktop crate's Cargo.lock goes stale when a shared crate gains a dependency (2026-10-22)

`clients/desktop/src-tauri` sits outside the workspace with its own `Cargo.lock`, so a dependency added to a shared crate such as `mp-core` leaves that lock stale until the next desktop build rewrites it.
Build the desktop crate after changing a shared crate's dependencies and commit its lock in the same change.

## A connect that restarts the daemon must probe mp --version again (2026-10-22)

The connector caches `mp --version` by the binary's path, size and modification time, so a connect that restarts the daemon probes again afterwards instead of trusting the cached answer (#0139, PERSO-107).
A test stands in for a second version with a wrapper script that switches the version it reports on `daemon restart` and touches itself, which changes the cache key.

## A host side effect in a shared crate is fenced by the test-support feature, not by cfg(test) (2026-10-22)

`#[cfg(test)]` holds only while a crate's own tests build it, so when the TUI's or the root crate's tests build `mp-core` as a dependency, `mp_core::notify` ran osascript or notify-send for real.
The fence is `cfg(any(test, feature = "test-support"))`, the feature every test suite turns on, and the fenced path records into `notify::test_sink` and panics when no capture is open, so a test that forgets to capture fails instead of posting a notification on the developer's machine.

## Rebase onto a recorded commit, since worktrees share origin/main (2026-10-22)

Every worktree of a repository reads the same remote-tracking refs, so another agent's `git fetch` moves `origin/main` between two steps of a rebase or an autosquash.
Record the target with `git rev-parse origin/main` right after the fetch and rebase onto that hash.

## A layout change that shifts every cell rewrites every golden frame (2026-10-22)

A layout change that shifts every cell (an outer frame, a margin) rewrites every golden frame at once, including the root crate's `src/tui_tests` snapshots.
A test that asserts several snapshots stops at the first failure and hides the rest, so run `cargo test --workspace --no-fail-fast`, accept, and run again until no `.snap.new` appears.

## A barging state gate starves a bootstrap behind a run of commits (2026-10-22)

`tests/daemon_events.rs::a_stalled_reader_does_not_delay_another_clients_round_trip` failed on the healthy client's `state.bootstrap` under parallel load, never on its `daemon.status` samples.
The state gate handed itself straight back to the burst thread that had just left it, because the waiter it woke was not yet scheduled, so the bootstrap waited out the rest of the 20 000-commit burst; the gate now admits waiters by ticket, in arrival order.
A second cost sat on the same path: `Outbound::position_of` built a cloned coalescing key for every queued entry on every push, and on a loaded machine a bootstrap's reply waited up to 1.9 s behind its own connection's drain; keys are now compared in place.
Fixing the key cost alone made the flake worse (18 failed binaries in 80), because a faster burst holds an unfair gate more of the time.
Its sibling `a_stalled_reader_is_told_to_resync_and_sees_no_domain_event_after_it` failed on a `diagnostic.check_changed` after the resync: a lifecycle event, which the contract keeps through the poison, published once the account runtime has started; the test now rejects only domain kinds after the resync.
Neither reproduced in 105 isolated runs; both did with eight to sixteen parallel copies of the test binary and twelve `yes > /dev/null` processes on the 12-core Mac.

## Graph sends: request caps, header names, deletes and late 202s (#0063, 2026-10-22)

Graph caps every request near 4 MB, MIME draft creation included.
A larger message is a MIME draft without its big attachments, then one `POST .../attachments` per file under 3 MB (2.5 MB of file here, since base64 inside JSON grows it by a third) or `createUploadSession` with ordered `Content-Range` PUTs under 4 MB to the pre-authenticated `uploadUrl` (no bearer token), then `/send` ([src/send/graph_submit.rs](../src/send/graph_submit.rs)).
`internetMessageHeaders` accepts only `x-` names, so threading on Graph means MIME or `createReply`, never the JSON resource.
A JSON draft is found again through a `singleValueExtendedProperty` carrying our `Message-ID`, which `$filter` can read.
`DELETE /me/messages/{id}` moves the item to Deleted Items; discard your own unsent drafts with `POST .../permanentDelete`.
`sendMail` and `/send` answer 202 and finish later, and a 5xx from the front end can arrive after Exchange took the message; only a 4xx, or Graph's throttling (429, a 503 with `Retry-After`), proves nothing went out.
A 404 on a draft's `/send` proves nothing either: a draft whose earlier send was taken late has already left Drafts.
A resume that finishes a send also has to retire the draft file the send came from, or the next `mp draft send-approved` sends it again under a fresh `Message-ID` (src/send.rs, `retire_draft_of_row`).
A send marker that fails to commit has to stop the send: logging it and sending anyway leaves a row the resume reads as never sent, and one crash later the message goes out twice (`graph_submit::mark_started`, `DurableSend::mark_started`).
A `failed` row whose send had started may still have arrived, so its draft file must not be sendable under a fresh `Message-ID` until the row is retried or discarded (`outbox::refuse_a_finished_draft`).
A guard that reads the marker as "may have arrived" makes every write of `failed` a second decision: a path that fails a row with proof that nothing went out (a clean failure, an SMTP refusal from every recipient) has to clear `submission_started_at` in the same UPDATE, or the corrected resend is refused with a false warning (`outbox::record_per_recipient`).
A discard that has to reach the server cannot refuse when the server is unreachable without trapping the row; commit the delete and a cleanup record together, and let the next resume talk to the server (`outbox::discard_graph`, `graph_submit::clear_server_cleanups`).

## A Graph item id changes when the item moves, unless you ask for immutable ids (#0063, 2026-10-22)

By default an Outlook item's Graph id encodes its folder, so a draft's id stops resolving (404) once `/send` moves it to the Outbox and then to Sent Items, and so does any message id after a move between folders.
Code that records an id to read the item back later (the outbox's `graph-draft:` line) then cannot tell "on its way" or "sent" from "deleted", which is the distinction the resume's never-twice rule rests on.
Send `Prefer: IdType="ImmutableId"` on every request that returns or takes such an id, creation included, so the id is the immutable one from the start and keeps resolving through every move ([src/graph.rs](../src/graph.rs), `PREFER_IMMUTABLE_ID`).
Keep it on all of them, folder lookups whose ids are compared with `parentFolderId` included: a mix of default and immutable ids for one item never compares equal.
The sync path still records default ids; the two are kept apart rather than converted.

## A refusal changed on purpose shows up as an oracle diff (2026-10-22)

The oracle parity tests (`tests/daemon_admin_slice.rs` and the other slices) compare the daemon's refusals with the pre-daemon binary's byte for byte, so a deliberate change to a refusal path, such as PERSO-155's fetch on miss, fails the oracle comparison.
Assert the new sentence explicitly beside the oracle's for that one case, and keep the comparison strict for the rest of the command.

## A request-level parity check builds the desktop's query with mp_core, not the mock's literal (2026-10-22)

The desktop's vitest mock answers `search_query` without `mp_core`'s query renderer, so its query string is not the one the real app sends.
A TUI test that checks its search request against the desktop's builds the expected query with `mp_core::search::SearchFields` and `to_query_string`, which is what the desktop's `search_plan` calls.

## A new TUI compose mode is boxed to keep Overlay small (2026-10-22)

`Overlay` carries `ComposeWizard` inline, so a `ComposeMode` variant with a large payload trips clippy's `large_enum_variant` on `Overlay`.
Box the variant's payload, as `ComposeMode::SearchForward(Box<SearchForward>)` does, instead of allowing the lint.

## A daemon read with a server leg is tested through its fetcher, with no server (2026-10-22)

No test server exists for IMAP or Graph, so a test of a server-only search hit used to reach only the `-32603` refusal.
The daemon's `ServerCopies` takes its downloader as a `Fetcher`, and a test that hands it a counting fetcher answering fixed RFC 822 bytes runs `message.get`, the materialisers and the export of a hit end to end and counts the downloads.

## A hidden copy of a global clap flag takes it off one subcommand (2026-10-22)

A clap subcommand that defines an argument with a global argument's id stops clap from propagating the global one into it, and a value written there still lands in the parent's field.
A hidden copy plus a runtime refusal therefore takes a global flag off chosen subcommands, wherever on the line it is written, which is how `-A` is refused on the commands that act on no account.

## A removed subcommand's bare name becomes a draft selector (2026-10-22)

When a subcommand is removed, its bare name falls through to `mp`'s positional SELECTOR and becomes a draft preview.
Test the retirement with a flag of the old command (`unexpected argument`), not with the bare word.

## TestDaemon carries the config-directory override too (2026-10-22)

`TestDaemon` has to carry the test thread's config-directory override onto its runtime threads and its session thread, not only the data root.
Otherwise the signature methods resolve `~/.config/mailypoppins/signatures` on the developer's machine.

## An operation's second event goes through OperationHandle::announce (2026-10-22)

An operation that causes a second event, such as a send that bumps the contact index, publishes it through `OperationHandle::announce`, which queues it with the operation's own events.
Threading the shared state into the engine function instead couples the engine to the daemon.

## A candidate account never borrows a configured account's token (2026-10-22)

The setup wizards describe an account before it exists, and the daemon dials the servers that description names (`config.probe`) and signs it in (`config.oauth2_login` with `candidate`).
Token caches are keyed by account name, so a candidate named like a configured account read that account's cached token and sent it to whatever SMTP or IMAP host the candidate named, and its sign-in overwrote that account's token even when the wizard was then abandoned.
A candidate's sign-in is now staged under `tokens/candidates/<name>.enc`, which no account name can reach since names never contain a path separator; a probe reads only the staged token, and `config.init` or `config.add_account` renames it over the real cache after the file is written and before the runtime starts.
Anything a client describes but the configuration does not yet hold gets its own key space, never the configured one.

## async-imap's special-use attributes need their own arms (#0141, 2026-10-22)

`NameAttribute::Sent`, `Trash` and the rest are variants of their own, so a catch-all `format!("{other:?}")` rendered them as `Sent` without the backslash.
Nothing read them before discovery, so the bug stayed invisible until role detection matched nothing.

## A capped target must not count against the prune gate (#0141, 2026-10-22)

The #0072 coverage gate treats any short download as a partial pass.
A folder synced only to its newest 50 messages on purpose would suspend every prune on the account for as long as it held more than 50.
`SyncTarget::window` exempts the deliberate shortfall but still counts messages it failed to write.

## A window over a by-id download is the newest N of the folder, not N of the new ones (#0141, 2026-10-22)

Graph downloads what the store lacks by id, so capping the new messages at 50 took the next older 50 on every pass, and the backlog flag asked for the next pass at once: the trash drained in full over a few minutes.
A windowed target selects among the folder's newest `window` messages, held or not, as the IMAP window takes the newest UIDs, and never owes a backlog.

## Match a typed mailbox name one tier at a time across every row (#0141, 2026-10-22)

Matching the store key, the label and the server name of one row before moving to the next let the `\Trash` folder, labelled `Trash` and sorted first, capture a pinned folder whose name is `Trash`.
`mp_protocol::state::pick_mailbox` matches every row's key, then every row's label, then every server name, and every client goes through it.

## Graph resolves an English well-known name whatever the mailbox's language (#0141, 2026-10-22)

`/me/mailFolders/inbox` and the English display names map to the well-known folders, so a config naming `Inbox` or `Sent Items` designates the folder a German mailbox lists as `Posteingang` or `Gesendete Elemente`.
Matching config names against the listing by name alone added a second folder for the pin and synced the inbox twice.
A Graph display name is plain text, too: decoding it as modified UTF-7 turned `Q&A-2024` into `Q2024`.

## Discovery writes the store, so a guarded pass lists under the engine turn and only after the transport loads (#0141, 2026-10-22)

Listing before `run_sync_guarded` opened an IMAP session while another engine held the lock (`engine_lock_ingest_cli`).
Taking the turn for an account with no password held the lock a newly added account must leave free (`daemon_config`).

## Agent git commands that open an editor hang (2026-10-22)

The agent environment exports `GIT_EDITOR=nvim`, so `git rebase --continue` waited for input until the call timed out.
Run git with `GIT_EDITOR=true`, and `GIT_SEQUENCE_EDITOR=true` for a rebase with `--autosquash`.

## The TUI's process is the CLI's, preamble included (2026-10-22)

`mp` with no subcommand is the TUI, and it runs `main`'s client preamble first: the secrets backend was opened and the SMTP credential loaded for the default account before the first frame, whatever the TUI crate itself did.
Taking the credential loads out of `mp-tui` was therefore half of "no secret in the TUI process"; the other half is `launches_tui` in `src/main.rs`, which skips both reads.
A boundary that is drawn around a crate has to be checked against the binary that links it.

## Ask what an action needs on the thread whose result decides it (2026-10-22)

The startup auto-fetch skips an account with no server credentials, and the credentials are the daemon's `account.credentials` answer now.
Asking for them on a thread of their own raced the account's open, whose landing decides the auto-fetch; asking on the same thread before `mailbox.list` and carrying the answer in `BgResult::AccountOpened` orders the two by construction.
An account whose answer never came is not refused client-side: the daemon decides and words the refusal.

## A route table that only agrees with its twin can drift from the calls (2026-10-22)

`commands::route` and `ACTION_ROUTING` in `src/tui_tests/actions.rs` agree by test, and both still said `SendContactVcard` issued `draft.create` after it moved to `contact.vcard_draft`, and that `draft.attach` was not built after it was.
Nothing compares the table with the calls an action makes, so a change of method has to be followed into both tables by hand, and a review of a routed action reads them.

## A test-support feature a crate's own tests need belongs in its own dev-dependencies (2026-10-22)

`cargo test --workspace` turns `mp-client/test-support` on for `mp-tui` through the root crate's dev-dependencies, so `Session::serving` compiled in the TUI's unit tests there and nowhere else.
`cargo test -p mp-tui` alone would not have it, so `clients/tui/Cargo.toml` names `mp-client` with the feature under `[dev-dependencies]` too.

## The daemon's own startup events land in every daemon test's stream (2026-10-22)

The daemon answers on its socket before its account runtimes start, and each start commits an `account.state_changed` and then refreshes the health checks, whose `diagnostic.check_changed` follows.
Until the tidy-up of 2026-10-22 the first start's refresh found the second account still opening and announced a warning, and the second announced the recovery, so every two-account startup published check events; an account still opening is now `ok` for `OPENING_GRACE`, but a start that comes up blocked or fails still publishes its check.
Polling `daemon.status` until no account is `opening` does not settle this: the runtime table reads `ready` before the report is committed and before the refresh runs.
A test that waits for its own events reads past the startup kinds with `tests/support/events.rs`, which classifies domain and lifecycle by `mp_protocol::events::DOMAIN_KINDS`; the daemon pins that list with a unit test over every `Change` variant and a debug assertion in `CanonicalState::publish`.
A test that needs a quiet stream takes its bootstrap with the owed reports read (`bootstrap_settled` in `tests/daemon_config.rs`) or leaves the checks a start moves out of its silence.
The race needs a moderately loaded machine: under very heavy load the startup finishes before the slow test client bootstraps, and the unfixed `daemon_operations` binary that failed 12 times in 320 runs at load 18 passed 320 of 320 at load 120.

`a_client_that_re_bootstraps_after_a_resync_receives_events_again` allowed three resyncs after the first, but every bootstrap arms another 20 000-commit burst, and when it commits more than the queue holds before the connection task writes the first event behind the reply, the client is resynced again with nothing delivered.
A second resync proves the poison was cleared, since a poisoned queue drops every domain event and never overflows into a second marker, so the loop is now bounded by its deadline alone; over 640 loaded runs it needed no extra round 563 times, one 73 times and two 4 times.

`mp daemon stop` used to return once the socket was gone, but the daemon unlinks its socket before its process ends, so `pgrep` could still list the pid; the stop now also waits for the process to exit, counting a zombie as exited because a daemon started in the foreground stays one until its parent reaps it.

`tokio::task::spawn_blocking` around the bootstrap's capture doubled its median latency under load (1.6 to 3.4 ms, p99 206 to 410 ms in the whole `daemon_events` binary), because the hop to a pool thread and back needs two more threads scheduled on a saturated machine.
`block_in_place` kept the latency at the baseline, but it panics on a current-thread runtime, which the TUI tests' in-process daemon runs on, so the bootstrap checks the runtime flavour first.

## The device-code dialog sends every sign-in cancel (2026-10-22)

The device-code dialog (`clients/desktop/src/components/settings/DeviceCodeDialog.tsx`) is always mounted and sends `operation_cancel` whenever the sign-in in `state.signIn` is marked as cancelling and has an operation id.
Another component that cancels a sign-in, such as the account wizard, should only dispatch `sign_in_cancelling`.
Calling `cancelSignIn` with an id as well sends the cancel twice, since the dialog's guard knows only the cancels it sent itself.

## The first-run wizard unmounts before its passwords are stored (2026-10-22)

On the first-run screen the account wizard unmounts as soon as `config.changed` lists the new account, which happens before `writeAccount` has stored the account's passwords.
Any work after the write must therefore not depend on the component still being mounted: `writeAccount` stores the passwords whatever the component's state, and only the overlay changes (the password dialog, the close) wait for the `shown` check.
The same holds for a connection test, which takes a still-mounted check so a wizard cancelled mid-test sends the typed password to no further probe.

## A SQLite trigger injects a write that does not land, or one that fails (2026-10-22)

A SQLite `RAISE(IGNORE)` trigger makes an UPDATE skip its row without an error, which is how a test injects a write that silently does not land; `RAISE(ABORT, ...)` injects one that fails.
The send tests in `src/send.rs` use both on the send-start marker, to hold back a send whose marker changed no row and one whose marker write failed.

## A scoped tracing capture misses a line another test's thread reached first (2026-10-22)

While only one subscriber is registered, tracing-core 0.1 (`Dispatchers::rebuilder`, the `has_just_one` path) caches a new callsite's interest from the default subscriber of whichever thread reaches the callsite first.
A test capturing through `tracing::subscriber::with_default` is that one subscriber while it runs, so another test reaching the same line on its own thread, with no subscriber, caches it as never wanted, and the capture then records nothing of it.
That was the empty capture of the desktop's `configuration::tests` (7 of 60 full `cargo test` runs on the Mac, in the stored-password and the probe tests, then none in 200).
The fix keeps a second, uninterested subscriber registered for the whole test binary (`SECOND_SUBSCRIBER` in `traced()`), so every callsite's interest is asked of every live subscriber, the capture included.
Rebuilding the interest cache inside the capture is not enough: a callsite another thread registers after the rebuild is cached by that thread alone again.
`the_capture_keeps_a_line_another_thread_reached_first` reproduces it deterministically when run alone.

## lettre refuses a message with no recipient unless it has an envelope (2026-10-23)

`Message::builder()` derives the SMTP envelope from To, Cc and Bcc and fails the build when all three are empty.
A draft's server copy (#0143) is never submitted and may have no recipient yet, so `send::build_server_draft` sets an explicit `.envelope(...)` naming the sender alone; the formatted bytes carry no envelope.

## `ts_bindings` runs only with `--features ts` (2026-10-23)

`crates/mp-protocol/tests/ts_bindings.rs` is gated on the `ts` feature, which `cargo test --workspace` never enables, so a type missing from the TypeScript export list passes every default run.
`FolderPolicy` sat unlisted that way until #0143; run `cargo test -p mp-protocol --features ts --test ts_bindings` after touching a protocol type.

## The desktop colour guard reads `#0143` as a hex colour (2026-10-23)

The desktop's colour-guard test scans TSX sources for hex colours, and a ticket number written `#0143` in a comment matches.
Write "ticket 0143" in TSX comments.

## `fs::rename` keeps the file's mtime (2026-10-23)

A rename moves the inode and keeps its modification time, so a file aged from the moment it was moved (the 30-day prune of `drafts/.retired/`) would be aged from its last edit.
`draft::retire_draft_files` sets the mtime to now after the rename.

## A half-typed frontmatter makes a draft vanish from every parse (2026-10-23)

A draft whose YAML does not parse while the user types is missing from `local_drafts`, and the first drafts mirror read that as "removed by hand": it deleted the server copy, and the other machine then retired the draft and left a tombstone that deleted the next push, until the draft was retired on both machines.
Three rules now hold in `draft_mirror::reconcile`.
A file whose `id:` a line scan reads still counts as present.
An absence acts only when two reconciles in a row see it under one UIDVALIDITY (`draft_absence`).
Only a send, a discard or a hand removal leaves a tombstone that deletes copies; a draft retired because its copy went is kept as `<name>.copy-gone.md` and comes back with the copy.
Between two machines, any inference that deletes is amplified by the other machine's reaction to it, so a delete must follow from something the user did.

## Re-hash a file before replacing it after a network wait (2026-10-23)

A pull reads the draft, fetches the server copy, and renames the rewritten file over the draft; a save in the editor between the read and the rename was lost.
`reconcile::pull_into` hashes the file again just before the rename and leaves a changed draft to the next reconcile, which sees both sides moved and keeps the save in a conflict copy.
The `draft_sync` row records the hash of the bytes the pull wrote, never a re-read, which could take in a save made after the rename and mark it synced so it is never pushed.
`LocalDraft::read` parses the very bytes it hashed (`parse_email_draft_content`), and a new file is placed with a hard link, which fails rather than replace a file that appeared since the name was chosen.

## Anything in a draft copy's body reaches the recipients (2026-10-23)

Outlook, Apple Mail and the Proton app can send a draft mp pushed without editing it, and its whole body then goes out.
The first build carried the draft file, Bcc and private frontmatter included, in an HTML comment of the copy; the copy's HTML part now ends with hashes only (`<!-- mp:copy v2 file=... src=... -->`), and the file rides in `X-Mailypoppins-Draft-Source` headers with its `bcc:` emptied, the Bcc coming back from the copy's own `Bcc` header.
Exchange keeps an APPEND's MIME until a client edits the copy and promotes no unmapped X-header to a property, and Proton Bridge drops unknown headers at the APPEND, so the headers are a best effort and a copy without them is read through its HTML.

## The first match of a marker in mail HTML is the sender's (2026-10-23)

A reply embeds the original's HTML verbatim, so a marker found by the first `find` in a draft's HTML may be one a sender planted, which is how a crafted draft could be imported.
`parse::draft_copy_mark` accepts only the last comment of the part followed by closing tags, the companion HTML of a reply or forward has every `mp:copy` and `mp:source` comment renamed (`parse::neutralize_draft_marks`), and a carried draft whose `server_message_id` is not the copy's `Message-ID` is read as a foreign copy.

## A first push changes the file it was queued for (2026-10-23)

The first push of a draft writes its `server_message_id`, so the bytes it pushes hash differently from the bytes the owed-push scan queued it for.
A failed push recorded with the queued hash was therefore queued again at every drain, piling up failed rows and announcing `mutations.rolled_back` each time.
`push::push` records the hash it runs for on its queued row (`pending_ops::note_push_hash`), and the scan skips a draft whose parked push is for its current hash.
Skipping it for good left a draft saved offline off the server until its next edit, so the skip lasts `pending_ops::PUSH_RETRY_COOL_DOWN_SECS` (the queue's 15-minute backoff ceiling) and then one fresh push is queued.
A retry that is parked again retires the draft's older failed row (`supersede_failed_pushes`) and, when that row was for the same bytes, is not counted in the drain's `failed`, so `mutations.rolled_back` is announced once per hash.

## A retired name with a counter must still read as its kind (2026-10-23)

A second draft of one file name retired because its copy went landed as `angebot.copy-gone-2.md`, which a reader matching `ends_with(".copy-gone")` took for a tombstone, so the copy that came back was deleted.
`reconcile::copy_gone_name` writes the names and `reconcile::copy_gone_original` reads them, `.copy-gone` with an optional `-<n>`, and a unit test round-trips every count.
Conflict copies were already safe: `daemon::watch::has_conflict_copy` accepts `.conflict` followed by anything starting with `-`.

## A quiet reconcile is not a dead one (2026-10-23)

The drafts reconcile that runs inside a sync tick logs nothing above `debug` when it finds nothing to do, so a daemon log at `info` shows no trace of it.
Before suspecting a reconcile that never runs, check for the scheduler's `[scheduler] <account> ...; ticking` lines: a tick that ran is a reconcile that ran.

## A queued op outside a mutation method waits for the next tick (2026-10-23)

A `pending_ops` row that a mutation method queues is drained seconds later because the method calls `AccountRuntime::request_drain`.
A row queued anywhere else (a send settling its draft, the watcher, a reconcile) sits until the account's next sync tick, up to `imap.sync_interval_secs`, unless that code path calls `request_drain` itself; the send method's `drain_after_send` exists for exactly this.

## `resolve_attachment_paths` does not check that a file is there (2026-10-23)

`send::resolve_attachment_paths` joins an entry to the draft's directory and expands a folder, but a plain path comes back whether or not a file exists at it.
Code that needs to know whether an attachment is present here, such as the drafts mirror deciding whether an approval travelled with its attachments, checks each path with `is_file()`.

## async-imap routes mid-command EXPUNGEs to a side channel (2026-10-23)

async-imap 0.11 sends an untagged `EXPUNGE` that arrives during `UID FETCH` or `UID STORE` to `Session::unsolicited_responses`, not to the command's own stream.
That channel is bounded at 100 and silently drops once full, so code that relies on sequence numbers empties it before the command and checks it afterwards.
async-imap also treats an EOF as a clean end of stream, so a dropped connection can look like an empty result instead of an error.

## A copy gone with its row still there is a draft that left (2026-10-23)

A push that read "no copy under the draft's `Message-ID`" as "nothing to replace" APPENDed a fresh copy of a TUM draft the other machine had already sent: the TUI's send key approves before it sends, the approval owes a push, and the push drained right after the guard refused the send.
Had it drained before the claim, the claim would have taken that copy and sent the draft twice.
A row that names a copy under the current UIDVALIDITY, with no copy left at all, means the draft was sent or discarded elsewhere; `push::push` now does nothing for it and leaves the file to the reconcile's copy-gone retirement.
Any code that writes a server copy must ask whether the copy it replaces is still there before treating its absence as a clean slate.

## An operation's error reaches its client, not the daemon log (2026-10-23)

`OperationHandle::fail` hands the error to the client that started the operation and writes nothing to the daemon log, so the send guard's first live refusal on the home server left no line in either daemon's log, only the TUI's status line.
A refusal that matters for reconstructing an incident later (the send guard's, in `send_guard::log_refusal`) logs itself at WARN with the account, the draft and the `Message-ID` before it returns.

## A retired config value stays a variant, or every account goes down with it (2026-10-23)

`GlobalConfig` deserializes in one piece, so deleting the `oauth2` variant from `AuthMethod` would make a config that still names it fail to parse, and the daemon then serves zero accounts (`ConfigState::Invalid`).
The retired value is kept as `AuthMethod::RetiredOAuth2`, which every path that would run the account refuses with one sentence (`config::retired_oauth2_message`), and `start_account` records it as a failed start, so that account alone is `blocked` while the rest serve.

## A git worktree has none of the checkout's local .gitignore files (2026-10-23)

The repo's `.gitignore` files are local-only, so a worktree made with `git worktree add` (or pi-subagents' `isolation: "worktree"`) starts with no ignore rules at all.
A `pnpm build` of the website in such a worktree leaves `website/dist/` and `website/.astro/` untracked, and a broad `git add -A` commits them.
`wt switch --create` avoids it, since its setup hook copies the `.gitignore` files in; in a bare worktree, stage paths by name or copy the checkout's `.gitignore` files in first.

## A draft file is not the only record of its server copy's Message-ID (2026-10-25, PERSO-192)

The mirror wrote `server_message_id` into the draft file at the first push and kept it nowhere else, so a file rewritten whole from the scaffold `mp new` printed lost the only link to its copy.
The next push then minted a fresh Message-ID, found no copy under it while a `draft_sync` row existed, and took the draft for sent elsewhere: the push and the send refused, the reconcile retired the file and imported the old copy back as a ghost draft.
Worse, `send_guard::guards` read only the file's key, so the send of such a draft skipped the claim and the double-send protection silently.
The row now repeats the copy's Message-ID and puts it back into any file that lost it, before the push, the reconcile and the daemon's send read the draft; a row from an earlier build learns it from the file or from the copy its UID names.
A field a file carries for the system's own bookkeeping needs a second home the user's edits cannot reach.

## Bookkeeping a file carries is written before the file is handed to an editor (2026-10-27, PERSO-231)

Every client opens a new draft in an editor the moment `draft.create` returns, and the first push, seconds later, wrote `server_message_id` into that file under the open buffer.
Saving the buffer dropped the key, which the PERSO-192 row restore then wrote back under the buffer a second time; not saving dropped the edits.
The key is now minted in `created()` before the path goes out, so the first push of a draft mp created reads the file and writes nothing.
Bookkeeping a file must carry belongs in it before anyone else can open it; a write after hand-off races whatever editor holds the file, and the editor wins.

## A contacts rebuild races every writer, and row ids cannot tell it what it counted (2026-10-28, PERSO-234)

The daemon's sync tick never fed the contacts cache, so a correspondent seen only through it stayed unsearchable until `mp contacts rebuild`, and a reinstall never rebuilt an old cache.
`messages.id` has no `AUTOINCREMENT`, so SQLite gives a deleted newest row's id to the next insert, and a "highest row id walked" watermark skipped that insert for good.
Each observation is now numbered from a process-wide sequence drawn where its row commits, and a rebuild takes a window mark before its walk reads the store; a number drawn at merge time is always newer than any past mark and can never be recognised as already counted.
A rebuild that replaces the cache carries over what every concurrent writer merged meanwhile, sends included, through that window.
Only data actually in the stored row can be "already counted": the Sent copy has no Bcc header, so a send's Bcc recipients are always merged.

## A Mail selection found again by selector takes the row's message ID too (2026-10-29, PERSO-200)

The desktop app opens an event's invitation mail with a selection that knows only the selector (`message_id: ""`), and the list cursor matches a row on message ID and selector together.
Confirming the selection while keeping the empty message ID, or the selector the event carried, leaves the cursor on no row and Mail shows nothing.
A listed twin row adds `/<uid>` to its selector (`Selector::for_listed`, PERSO-244), so the exact selector match fails as well; the re-check now compares selectors with the UID set aside, prefers the row with the event's row id, and copies the row's message ID and selector into the selection.

## A hand-edited ts-rs binding has to follow the Rust doc comment too (2026-10-29, PERSO-200)

ts-rs copies a type's Rust doc comment word for word into the `.ts` binding, and `generated_bindings_are_current` compares the whole file text, comments included.
Rewording a doc comment on an exported type is therefore a binding change: a TS file edited by hand on a machine that cannot run the desktop crate's tests has to carry the new wording exactly, in ts-rs's ` * ` block layout, or the Mac's test run fails on a comment.

## TestDaemon's data-dir override does not reach a bare thread (2026-10-29, PERSO-200)

`TestDaemon` carries the test thread's data and config overrides onto its runtime and session threads, but not onto a bare `std::thread::spawn` or the daemon's `HOOK_RUNTIME` threads, which start with no override (see "The data-root override is thread-local" above).
A daemon path that reaches the store from such a thread resolves the developer's real data directory and writes there from a test.
A test of that path runs a real `mp daemon run` process with the data directory in its environment, as `tests/cli_calendar.rs` does, instead of the in-process fixture.

## Graph calendar delta trims an occurrence to its ids and times (2026-10-29, PERSO-200)

Graph calendarView/delta, per-calendar and default, trims an occurrence to id, seriesMasterId, type, start and end, while the windowed calendarView returns it in full; keep the series master and inherit the missing fields from it, never default them.
Without the master's all-day flag and zone an all-day holiday reads as a timed 01:00-01:00 block, so the adapter places the times with those two before converting, and hands the rest to `Event::inherit_from`, the same call the store re-derives a cached occurrence with when only its master changes.
A trimmed occurrence whose master cannot be read is stored as sent and not marked inheriting, since a later master could fix its details but not its time, and the sync hands back no token, so the next one is a baseline that reads every master again.

## Exchange ignores an iMIP REPLY whose TZID has no VTIMEZONE (2026-10-29, PERSO-200)

Exchange ignores an iMIP REPLY whose TZID has no VTIMEZONE; copy the request's VTIMEZONE text verbatim, because icalendar 0.17 adds DTSTAMP and UID to every block it renders and re-sorts its lines.
Proton's outbound processing (Bridge and Proton SMTP) rewrites an iMIP REPLY from multipart/alternative with an inline text/calendar method=REPLY part into multipart/mixed with the calendar as `attachment.ics`, and drops Content-Class; an Exchange organizer (TUM on-prem) then does not register the answer, while the identical reply sent from a plain IMAP/SMTP account (OVH Zimbra) registers.
mp cannot fix this from its side: the workaround is to answer from a non-Proton account or in the Proton web client.

## A Graph calendar write needs the Windows name of every IANA zone, not only CLDR's 001 rows (2026-11-03, PERSO-255)

Graph names an event's zone by its Windows name, and CLDR's windowZones maps each Windows zone to one IANA name on its territory 001 row and to more on the other territory rows.
A reverse lookup built from the 001 rows alone misses the system's own zone for many users (Europe/Vienna, Europe/Zurich, America/Toronto), and CLDR spells some zones by their old names (Asia/Calcutta, Europe/Kiev) while macOS reports the new ones.
Such a zone falls back to UTC, which keeps a single event's instants exact but makes a series drift an hour across each DST change, so the reverse table takes every territory row plus the aliases of `bcp47/timezone.xml`, and the generator asserts no IANA name maps to two Windows zones.

## Graph's patternedRecurrence fills every pattern field whatever the pattern type (2026-11-03, PERSO-255)

A weekly rule arrives with `dayOfMonth` 0, `month` 0 and `index` "first", and an open range with `endDate` 0001-01-01.
Each pattern type reads only the fields it names, and a zero or year one reads as no value.

## A delta-synced calendar cache keeps old defaults for every newly read field (2026-11-04, PERSO-255)

A delta sync revisits only the events that changed on the server, so after a build starts reading a new field the rows an older build wrote keep that field's default until their event changes.
Live, a series occurrence read as a single event and a Teams meeting had no Teams flag until `mp calendar rebuild`.
Bump `store::calendar::MODEL_VERSION` in the same change as the read: a store stamped with another version drops its sync tokens on open, and the next sync of each calendar is a baseline.

## Graph answers a repeated transactionId by body: same event, or a 400 naming it (2026-11-04, PERSO-255)

Probed live on EVOQS: a second POST with the same `transactionId` and an identical body returns 201 with the existing event, and only one event exists.
A second POST whose body differs gets 400 `ErrorDuplicateTransactionId`, with the existing immutable id under `@event.existingEventId`; after a delete the same id creates a new event.
The create adopts that id and PATCHes it, and a PATCH replaces each field it carries and keeps each it omits, so the replay sends empty values (`displayName ""`, an empty body, `attendees []`, `isReminderOn false`) to clear what the retry left out.
A reminder left to the mailbox default cannot be put back by a PATCH and keeps its old value.

## An all-day Graph event sent as UTC midnights spills into the next local day (2026-11-04, PERSO-255)

Graph keeps an all-day event's dates whatever zone it was sent in, but stores the midnights as instants, so midnights sent as UTC are 01:00 to 01:00 for a Berlin user and a calendarView or free/busy range sees them on the next day.
The write sends the midnights under the Windows name of the event's zone, the host's when none is named; the token has no `MailboxSettings.Read`, so the mailbox's own zone is not read.

## The calendar fake must outlive one call for a write to survive a poll (2026-11-04, PERSO-255)

The daemon used to rebuild the fake backend from `MAILYPOPPINS_DAEMON_FAKE_CALENDAR` at every call, so an event created in one operation vanished at the next poll.
It keeps one fake per spec and account for the life of the process (`FakeCalendarBackend::armed`).

## cargo insta accept without --workspace leaves the TUI crate's snapshots pending (2026-11-04, PERSO-255)

`cargo insta accept` run at the root accepts only the root crate's snapshots; the TUI golden frames live in `clients/tui` and need `--workspace`.
ts-rs also warns "failed to parse serde attribute" on `#[serde(deserialize_with = ...)]`; `#[serde(with = "module")]` plus `#[ts(as = "...")]` keeps the generated type right.

## Graph drops isOnlineMeeting on a calendar that allows no online-meeting provider (2026-11-04, PERSO-255)

Graph silently ignores `isOnlineMeeting: true` on a calendar whose `allowedOnlineMeetingProviders` is empty (a mailbox with no Teams licence, as EVOQS): the create succeeds with `isOnlineMeeting: false` and `onlineMeetingProvider: "unknown"`.
The online-meeting capability is therefore read per calendar from that list, and `calendar.list` reports `online-meeting` only on a calendar that names `teamsForBusiness`.
The calendar list is read in full at every sync, so a new `Calendar` field needs a store column but no `MODEL_VERSION` bump.

## A required field added on one branch breaks the other branch's test initialisers only after the merge (2026-11-04, PERSO-255)

Git merges a new struct field on main and a new struct literal on a branch without a conflict, because the two edits touch different lines.
The merged tree then fails to compile in a test that builds the struct by hand (main's `Calendar::online_meeting_providers` against a reminders test on the slice 8 branch).
After merging a long-lived branch, run `cargo test --workspace` before calling the merge clean: the compiler, not git, is the conflict check for new required fields.

## user-event types the letter of a Meta chord into a focused field (2026-11-04, PERSO-255)

In jsdom, `user.keyboard("{Meta>}p{/Meta}")` on a focused input appends `p` to its value, as no browser does for Cmd+P; `{Control>}p{/Control}` types nothing.
A test that a chord stays the field's while a text field has focus therefore checks the focus and that no dialog opened, not the field's value (`keymap.test.tsx`, "ignores keys while a text field has focus").

## A desktop view's own key shadows a shared key, so check VIEW_SHARED_KEYS first (2026-11-04, PERSO-255)

The desktop app's `X` dismisses the newest notice in every view, and a full-pane view's own binding wins over the keys every view shares (`VIEW_SHARED_KEYS`), so a view that takes one of those keys silently loses the shared action there.
Check that list before giving a view a key; the calendar's cancel or delete took `D` instead of the planned `X` for this reason, in the TUI too, so both clients keep one key.

## An event patch's time is read against the cached event (2026-11-04, PERSO-255)

`event.update` reads a patch's time against the event the cache holds: a new start alone keeps the event's length, and an `all_day` with no last day keeps it too.
A client that switches a timed event to all-day without a last day must therefore send `duration: P1D`, or the daemon makes the event as long as it was.

## A retried cancel or delete needs a record of the removal to settle from (2026-11-04, PERSO-255)

A cancel or delete takes the event out of the cache once the server answers, so a client whose operation vanished and retries finds nothing to recognise, and the retry was refused as an unknown event.
The removal is recorded in `calendar_removed_events` in the same transaction as the cache delete, and a retry of the same method settles from that record with the first call's result without reaching the server; an id the cache never held is still refused.

## A limit counted on UTC instants shifts by an hour across a DST change (2026-11-04, PERSO-255)

A limit counted on UTC instants shifts by an hour across a DST change: count a user-facing range in the zone's calendar days, and keep a day of margin under a server limit that can only measure elapsed time.

## A silent answer to a meeting carries neither a comment nor a proposal (2026-11-04, PERSO-255)

Graph refuses `accept`, `tentativelyAccept` and `decline` with HTTP 400 when `sendResponse` is false and the body carries a `comment` or a `proposedNewTime` ("'SendResponse' must be true when 'Comment' is not null"), so the daemon refuses either pair before the call.

## Exchange mails a proposed time as an iCalendar COUNTER (2026-11-04, PERSO-255)

Exchange mails an attendee's proposal to the organizer as `METHOD:COUNTER`, written in the attendee mailbox's own zone with the instants exact and the original slot in `X-MS-OLK-ORIGINALSTART` and `X-MS-OLK-ORIGINALEND`.
A decline that carries a proposal still removes the meeting from the attendee's calendar, as any decline does.

## Graph's delta never names an occurrence that left its series (2026-11-04, PERSO-255)

Graph's calendarView delta re-sends a series whole (the master and every occurrence in the window) when anything in it changes, and never names an occurrence that left it, whether deleted, cancelled or dropped by a shorter rule; only a removed master is reported.
A master's `cancelledOccurrences` appears only on an explicit `$select`, not in the delta, so mp prunes a re-sent series to the occurrences that came (`SyncResult::resent_series`) and re-baselines the calendar after its own series writes.
A master re-sent with none of its occurrences (its only one in the window deleted, or a change outside the window) says nothing about which cached occurrences remain, so mp reads `GET /me/calendars/{id}/events/{master}/instances` over the window, one request per lone master, and prunes to that answer; a failed read prunes nothing and leaves the repair to the next baseline (PERSO-268).
`instances` answers a plain occurrence in full, yet it still takes every detail from its master, so mp flags it inheriting as it does a trimmed delta occurrence; otherwise a later rename whose `instances` read fails would never reach it.

## A recurrence patch must name its zone, and a master's time change drops the exceptions (2026-11-04, PERSO-255)

A recurrence PATCH without `range.recurrenceTimeZone` resets the series' zone to UTC, so every rule mp writes sends the Windows zone.
A master's time change drops every exception of the series, as Outlook does, while a subject or location change keeps them.

## Typing into a dialog right after it appears races its initial focus (2026-11-04, PERSO-255)

A vitest test that types into a base-ui dialog right after `findByRole("dialog")` races the dialog's initial focus, and passes in the full suite only by timing; wait for `dialog.contains(document.activeElement)` first.

## Focusing a base-ui dialog's child on mount takes over its return focus (2026-11-05, PERSO-269)

base-ui's Dialog `initialFocus` focuses one animation frame after the popup mounts, so keys typed at once still reach what was behind it; a child focused synchronously through a callback ref closes that gap, but the popup then records that child as what had the focus before opening and drops the focus on `<body>` at close.
An explicit `finalFocus` handing back the element captured in the ref fixes the return, and the capture must skip a focus already inside the child and never clear what it holds, because StrictMode attaches a callback ref twice and the second attach sees the child focused (`RsvpDialog.tsx`).
`renderApp` renders under StrictMode as main.tsx does, so such a test needs nothing extra.

## A Tauri listen mock must unlisten per registration (2026-11-05)

Tauri's unlisten removes one registration by event id, and an effect can call it only once `listen` has answered, which is after a StrictMode remount has registered again; a mock that keeps one handler per event and clears it on unlisten drops the remount's listener, so menu events reach nothing in tests while the dev build works (`fixture/backend.ts`).
An effect that reads from the daemon under StrictMode reads twice unless the remount joins the first read in flight (`joinRead` in `src/lib/inflight.ts`, which `readText` and the draft preview use); a cache filled on answer is not enough, and a read that a reset dropped on its way must neither cache its answer nor clear the newer read under its key.
A read joined only while in flight costs nothing in release, since nothing is cached; key it on every argument and generation the answer depends on, or a re-read joins a stale request.

## TUI colours that hold on a light terminal (2026-11-05, PERSO-255)

`theme.selection` is a foreground for the `surface` cursor row only: on a modal's Reset ground in the terminal theme it is White and vanishes on a light terminal, so a modal's focused row uses `widgets::focus_style` (`heading`, bold, Magenta in the terminal theme).
A full-block fill on two adjacent TUI rows merges into one tall block; the seven-eighths block (U+2587) keeps each row's busy cells apart.
In the default theme `theme.code` equals `theme.selection`, so the golden frames' style runs tag a `code`-coloured cell as `fg:selection`, and the goldens do not tag `heading` at all, so a focus cue in that colour shows there only as `bold`.

## Naming rows that clash needs a cascade of cuts (2026-11-06, PERSO-255)

No single truncation tells clashing addresses apart in a twelve-cell column: a start cut loses a difference at the end (info@company-a.de, info@company-b.de), a middle cut loses one just after the @ (office@ls1.tum.de, office@ls2.tum.de).
`row_names` in `clients/tui/src/ui/availability.rs` gives each row the first of a start cut, a middle cut and a cut around where it differs that reads unlike every other row, and settles rows round by round so no later row lands on a taken name; a review that removed each cut in turn found every one pinned by a test.

## A wrapped Paragraph clamps its scroll by its rendered rows (2026-11-05, PERSO-270)

A wrapped `Paragraph` cannot clamp its scroll by `lines.len()`: the event card counts its rendered rows with `Paragraph::line_count(width)` (ratatui feature `unstable-rendered-line-info`, which a ratatui upgrade may rename) and clamps the stored offset in the `&mut App` renderer, so `k` moves the view at once however often `j` was pressed past the end.

## State-gated key hints live on the overlay, not in KEYMAP (2026-11-05, PERSO-270)

A hint bar or footer whose keys depend on an overlay's state cannot come from KEYMAP, which is static: the state-gated list stays on the overlay (`EventCardOverlay::key_hints`) and every surface reads it, so the card's footer and the hint bar cannot drift.

## A help row's words join the palette's search text (2026-11-04, PERSO-255)

A new KEYMAP row's description joins the desktop palette's search text with its section title, so a word in either can pull the row into another row's ranking test: "edit form" in the event card's `p` row made "edit event" match two rows in `rank.test.ts`.
A match can also come from inside a word: the card's `e` row ("...in $EDITOR") matches "edit event" through "EDITOR" and the section "EVENT CARD" (PERSO-270).

## insta stops at a test's first failing snapshot (2026-11-04, PERSO-255)

insta stops at a test's first failing snapshot, so a change that moves many snapshots takes one run per snapshot; `INSTA_FORCE_PASS=1` writes every `.snap.new` in one run for review.

## Driving the desktop app with WebDriver while someone uses the Mac (2026-11-06, PERSO-271)

WebKit marks the page of a hidden, off-screen or occluded window hidden (no animation frames, throttled timers), and `ActivationPolicy::Prohibited` does too, so a background end-to-end run keeps the window on screen, transparent, click-through and at the back, as an Accessory app, with WKWebView's `_setWindowOcclusionDetectionEnabled:` off before the window is ordered in again (`clients/desktop/src-tauri/src/e2e.rs`).
`@wdio/tauri-service` asks `tauri-plugin-wdio` for window states before every find and waits 5 s when the app lacks that plugin; an explicit `switchToWindow` in the `before` hook turns that recovery off.
WebDriver clicks on an `<option>` do not change a native `<select>` in WKWebView; the specs set `value` through the prototype setter and dispatch `change`.
The fixture settles a send 400 ms after it answers, so a spec checks a send's outcome after the outbox chip shows it, never right after the confirmation closes.
`tauri build --bundles dmg` opens Finder windows while it lays out the DMG; an agent building on a Mac someone is using passes `--bundles app`.

## In a worktree, pnpm exec and pnpm test install into the copied node_modules (2026-11-06, PERSO-274)

`pnpm exec` and `pnpm test` run pnpm's dependency check first, and when a worktree's copied `node_modules` lags the lockfile (the `@wdio/*` packages PERSO-271 added), pnpm installs into it, stops on the blocked build scripts and leaves an untracked `clients/desktop/pnpm-workspace.yaml`.
An agent in a worktree runs `./node_modules/.bin/vitest run` and `./node_modules/.bin/tsc -b` directly, or brings `node_modules` up to the lockfile in the main session first.

## A deliberate default change passes the parity oracle through an args adapter (2026-11-06, PERSO-273)

The pre-daemon parity oracle cannot learn a new flag, so a change of default order runs today's binary with the flag that names the old behaviour (`parity::without_sort_relevance`) and the oracle without it, rather than rewriting the oracle's reordered output.

## `date_sort` is a Unix timestamp, so undated is NULL or 0, never `<= 0` (2026-11-06, PERSO-273)

Ingest stamps 0 for an unparsable Date, and a real Date before 1970 is negative, so an undated test written as `<= 0` sorts those rows with the undated ones; test `IS NULL OR = 0`.

## The desktop list filter and the store's search both match parts of words (2026-11-06, PERSO-274, PERSO-276)

The list header's filter matches typed text anywhere in the subject and sender, and since PERSO-276 `message.search` matches a term of three characters or more anywhere in a word through a trigram index, and a shorter one as a word beginning.
Both fixtures (`clients/desktop/src/fixture/backend.ts`, `src-tauri/src/fixture.rs`) answer `search_local` by substring, so a one- or two-letter query inside a word passes in the tests and finds nothing against a live daemon.

## A debounce keyed on a derived query outlasts slow typing in a test (2026-11-06)

The desktop availability grid restarts its 500 ms wait when the query changes, not on each keystroke, so a test typing several characters that leave the query unchanged can outlast it under load and see an intermediate query.
Freeze `setTimeout` and `clearTimeout` with `vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] })` before the component mounts, drive input with `fireEvent` (user-event hangs under vitest's frozen clock), and move the clock with `act(() => vi.advanceTimersByTimeAsync(n))`.

## Driving the desktop app in a Lume macOS VM (2026-11-06, PERSO-271)

Cua Driver reaches the app's webview and native windows in the guest's background through the accessibility tree, but macOS's secure dialogs (the admin password prompt `coreautha` shows after Open Anyway) ignore its synthetic clicks and Return: the password lands in the field and OK does nothing.
Input through the VM's VNC port (`scripts/vm.sh vnc`, vncdotool, which Lume itself uses for its SIP setup) reaches them as a real keyboard and mouse; the first VNC click only makes the dialog key, a second one presses.
In the `macos-tahoe-cua` image that prompt then refuses the right password anyway: the guest's log shows `MKB password verification for keybag 3 returned -13` while `dscl . -authonly lume lume` succeeds, so the login password and the keybag disagree; the check stops at the prompt and `xattr -dr com.apple.quarantine` opens the app.
CuaDriver.app does not start its daemon at guest login (`open -g -a /Applications/CuaDriver.app` does, without fronting anything), and its first screenshot raises a screen-capture consent alert inside the guest, which `get_desktop_state` reports as `direct_capture_consent_required`; once allowed it survives reboots, so it belongs in the golden VM.
A pixel click through Cua Driver needs a `get_window_state` of that window in the same session, so it goes inside one `run_script`; separate `cua-driver call` processes refuse it with `window_never_read`.

## Two runs sorted the same way are merged, not concatenated (2026-11-06, PERSO-273)

The server leg excludes the local pass's Message-IDs, so its hits are mostly the newest, unsynced mail; listing them after up to 50 local hits under newest first hid exactly the mail the user searched the server for.
A client showing two passes in one date order merges them with the daemon's comparator (`ServerSearchSettled::arrange_after`, ties to the local hit) and inserts each streamed hit at its date (`SearchOrder::date_position`); only relevance concatenates.
Restore a cursor across a re-arrange by the row's prior index, not by a key an older peer may leave constant: an old daemon's hits all read `seq` 0.

## A wire `date_sort` is the UTC instant, empty when undated (2026-11-06, PERSO-273)

A row's wire `date_sort` is the UTC instant of the store's Unix stamp, `""` when undated (`resolve_date`, `wire_date_sort_of`).
A client deriving one from a raw `Date:` header goes through `resolve_date` too, or its rows sort by the sender's wall clock against the daemon's.

## A second FTS5 table joined with its own MATCH re-runs per row (2026-11-06, PERSO-276)

Joining two FTS5 tables each with a MATCH (`a MATCH ? AND b MATCH ?` on rowid) makes SQLite probe b by rowid per row of a and re-run b's MATCH each time: 1.4 s for `mail ab` on 2,250 messages.
Materialising each MATCH once in a `WITH ... AS MATERIALIZED` CTE that keeps its `bm25` score runs it once (17 ms).

## A trigram index alone loses what the word tokenizer's phrase matched (2026-11-06, PERSO-276)

Under unicode61, `don't` is the phrase `don` `t`, which matches "don’t" with the typographic apostrophe Outlook and Apple Mail write, and `follow-up` matches "follow up"; a trigram needle matches only the literal characters.
A substring term is therefore the word index's former rendering OR the trigram needle, which also keeps a body the retention sweep evicted before the trigram backfill findable by its whole words.

## SQLite's per-statement limits bound a query built per user term (2026-11-06, PERSO-276)

A join takes at most 64 tables, a compound SELECT 500 terms, and a statement 32,766 bound parameters in the bundled build, so a query that grows per typed word must not add a join per word.
Search tags each MATCH arm with its clause in one `UNION ALL` (chunked by 250), keeps the rows every clause matched with `GROUP BY id HAVING COUNT(DISTINCT clause) = n`, drops repeated AND clauses before rendering (a repeated phrase also counts twice in `bm25`), and checks the bind count against `Connection::limit` (rusqlite feature `limits`) before `prepare`, because the prepare error carries the whole generated SQL.

## The soak fixture template is cached by FIXTURE_VERSION (2026-11-06, PERSO-276)

The `daemon_soak` fixture template is cached under the temp dir by `FIXTURE_VERSION`, so an additive store table that a fresh store fills at creation but an old one backfills must bump it, or the soak's growth row reads the backfill as store growth.

## Parse an address header before RFC 2047 decoding, and rebuild only headers holding an encoded-word (2026-11-06, PERSO-261)

An encoded-word may decode to `(`, `)`, `"` or `<`, even inside a comment, and in the decoded text nothing tells such a character from syntax, so `=?utf-8?q?=28?= <x@y> (=?utf-8?q?=29?=)` decoded names no mailbox.
Ingest parses a header holding `=?` with `mailparse::addrparse_header` on the raw value and stores each mailbox with its name quoted when it holds syntax (`addresses::stored_mailbox`); a header without `=?` decodes to itself, so it is stored as it came, or every comment and bare display name is silently rewritten.
mailparse ends a comment at its first `)`, does not consume a `,` after a group's `;`, and reads a bare quoted local part as a display name running into the next mailbox, so its parse is kept only when the stored value reads every address the raw value names, and a rejected header is stored as those bare addresses, never decoded.

## A From is read for a block and for a reply by different rules (2026-11-06, PERSO-261)

Read a stored header mailbox by mailbox, cut at `,` and `;` outside quotes and comments, each by its last unquoted `<...>`; "one `<` means one mailbox" hid every blocked sender before the last.
A block tests every mailbox, but a reply picks one, the first holding a `<...>`, else the first: an older row stored decoded can read `x@blocked.example, <alice@ok.example>` from a name that decoded to `x@blocked.example,`, and the list row and the draft slug name that same mailbox.
A quoted string directly before `@` is a local part (blanking it turned `"john.doe"@x` into `@x`), a `<`, `,` or `:` inside a quoted string is never syntax, and an unclosed `"` voids only itself and what follows, or one stray quote splits `"Doe, Jane"` and Ccs the fragment `"Doe`.
Every change to these readers is mirrored in `clients/desktop/src/lib/mailbox.ts`, with a row in the table both test suites share.

## A daemon-side move publishes no row event (2026-11-06, PERSO-261)

`message.move`, `sender.block` and the sender runner publish counts but no row event, so a client's flat list drops moved rows only through its own optimistic removal or a reload.
A command whose moves the client did not make row by row (a block) is followed by a reload of the listings its answer's `moved` list names; `MessageRowDelta::Remove` for a `message:` resource is decoded by the TUI but nothing publishes it yet (PERSO-286).

## A rule the daemon enforces and a client must not offer against lives in mp-core (2026-11-06, PERSO-261)

What the blocked-senders list takes (`mp_core::blocklist`: no quoted local part, never the user's own address or domain) is one function the daemon, the TUI and the Tauri fixture call, and the desktop's TypeScript mirror is one function its fixture reads too.
A client offers a sender as `comparable_address` reads it, not as `extract_email_address` answers it, or the chooser offers `"john.doe"@x`, which the daemon always refuses.

## Anything attached to a received message is keyed by account and Message-ID (2026-11-16, PERSO-315)

A note keyed by its selector was orphaned when its mail was archived, since the selector names the mailbox and a twin's UID, and both change on a move.
Key such data by account plus `message_key(message_id)` (drafts by their id, in a separate namespace) and work out the selector when answering, preferring the mailbox it was set in.
A row then matches by `account` and `message_id`, never by selector, so every copy (Inbox and Sent, labels, twins) carries it.
A selector keeps `@` unescaped (`mp_core::selector::encode` treats it as unreserved), so a fixture that writes `%40` names no canonical selector and matches no row.

## An event carrying a whole list is built and published under the file's lock (2026-11-16, PERSO-315)

Publishing after the blocking task returns let two writers publish out of order, so a stale list could be the last event every client applied; `note.changed` and `sender.blocklist_changed` now publish while the lock is held.
Anything judged against the store while building such a list (a note's `orphaned`) treats "store not readable" as "cannot tell": a deleted store is not recreated until the next sync, and reading it as "gone" would flash every note orphaned during a resync.

## A KEYMAP change reaches the desktop's keymap.json and the parity gate

A key added to `clients/tui/src/app/keymap.rs::KEYMAP` changes `mp util dump-keys --json`, and `tests/phase5_parity_gate.rs` compares that with `clients/desktop/src/keymap/keymap.json`, so the branch regenerates it (`cd clients/desktop && MP_BIN=../../target/debug/mp pnpm gen:keymap`) or `cargo test --workspace` fails.
A key family under its own KeyCtx as `KeyAction::Manual` rows also needs its section in the gate's `surface_headings` and hand-dispatched count, in `docs/baselines/pre-daemon/manual-keys.md` and in `docs/baselines/phase5-manual-keys.md`; every golden frame needs its `_daemon` twin in `src/tui_tests/golden_frames_daemon.rs`.
The desktop palette then searches the new descriptions too, so `rank.test.ts` expectations move with the catalog.

## The Herdr app's terminals carry HC_TERMINAL_ID, not HERDR_ENV

A terminal the Herdr app shows has `HC_TERMINAL_ID` and the labels `herdr.space`/`herdr.tab` (`hc get $HC_TERMINAL_ID --json`); a hidden `hc run` terminal has the variable without the labels, so read the space before `herdr-app do pane.split`, which splits the focused pane.
On a machine without `herdr-app` (ENOENT, or "no Herdr window"), `hc run --bg --no-parent --keep --label herdr.space=<s> --label herdr.tab=tb<hex>` is what the app adopts as a new tab of that space; pi's `/branch` (`~/dotfiles/pi/.config/pi/extensions/branch.ts`) is the reference.

## A clipboard write after an await loses the key press's permission in WKWebView

Text that a daemon call returns later goes to `clipboard.write` as a `ClipboardItem` whose value is the pending `Promise<Blob>`, created inside the key handler (`clients/desktop/src/lib/clipboard.ts` `copyLater`).
A modal dialog also makes the shell behind it inert, so a panel its action opens stays out of the accessibility tree (and the tests) until the dialog closes in the same reducer step.

## A sent draft's id is answered from drafts/.retired/, for 30 days (2026-11-19, PERSO-317)

A fully sent draft is marked `status: sent` with `sent_at` and `message_id` and moved to `drafts/.retired/`, and the daemon's draft lookup scans only the top level of `drafts/`, so its id used to answer "no match".
The draft miss (`not_found` in `src/daemon/methods/draft.rs`) now reads the retired record to answer "already sent"; after the 30-day prune of `.retired/` the same id answers "no match" again.
A discarded draft is retired too, without `status: sent`, and keeps "no match".
A draft sent from the other machine is retired here by the draft mirror with its frontmatter untouched (`status: draft` or `approved`), so only its file name (`<stem>.copy-gone[-n].md`, read by `draft_mirror::reconcile::is_copy_gone`) tells it apart from one discarded here; the miss then says the copy left the server's Drafts folder, since the mirror cannot tell sent from discarded and no key links the record to a Sent row.
A command printed for the reader carries a value that may start with a dash in one word with its flag (`--subject=<subject>`): as two words clap reads `- Rechnung` as a flag, whatever the shell quoting.

## A method that reads received mail refuses a drafts selector before it asks for the store (2026-11-19, PERSO-316)

`message.get` and `message.thread` check the account, refuse a drafts selector, and only then call `ready_account`; in the other order an account with no store answers a drafts selector with the advice to run `mp sync`, which no sync makes true.
Only `message.get` adds the hint naming `mp <selector>`, `mp draft path` and `mp draft list`, since `mp mail show` and `mp mail export` are the reads it serves; `message.thread`, moves, flags and replies keep the selector's bare refusal.

## The outbox sweep leaves alone a row a send in this process holds (2026-11-19, PERSO-280)

`outbox::sweep_pending_sends` runs on every drain, not only after a restart, so a `pending_send` row with a start marker can be a submission this process is still running rather than a crash leftover.
A send or a resume claims the row's `outbox::LiveSubmission` before it commits the marker and holds it until the verdict is committed; the sweep and a resume skip a held row.
A slot dropped without a verdict leaves the row as ambiguous as a crash would, and the next sweep parks it.

## Restart a login service through the manager's restart, not a start after the socket stop (2026-11-19, PERSO-109)

systemd may still count the unit active for a moment after the daemon that took the socket stop has exited, and a `systemctl --user start` sent in that moment is a no-op that leaves the unit dead once systemd notices.
`mp daemon restart` asks for `systemctl --user restart` (`launchctl kickstart -k` on macOS) instead, which waits for the manager to see the exit (`start_route` in `src/daemon/service.rs`).

## A connect the daemon socket accepts proves a live daemon (2026-11-19, PERSO-109)

A Unix socket's listen backlog accepts a connect before the daemon's accept loop runs, so a daemon still starting accepts and does not answer yet, while a socket file whose daemon died refuses the connect.
`probe` in `src/daemon/lifecycle.rs` reads an accepted connect without an answer as a bound daemon worth waiting for, and a refused one as a stale file, which ends the wait at the answer window.

## The daemon answers before it opens any store (2026-11-19, PERSO-109)

`DaemonState::new` used to open every account's store on the main thread before `serve()`, and `Store::open` runs `PRAGMA integrity_check`, a walk of the whole file, on the first open of each store in a process, so the daemon answered nobody until the slowest check of its largest store was done.
`DaemonState::with_fetcher` now seeds every account from `config.toml` alone (`config_seeds`), each runtime start opens its store off the accept loop, and a store method refuses an account still opening with -32006 state `opening` rather than opening the store a second time.

## A status inside the server-search overlay goes through `App::set_visible_status` (2026-11-19, PERSO-216)

The search overlay covers the status bar and paints only `server_search_status` on its own line, so a `set_status` or `set_status_level` called while it is open is never seen.
`App::set_visible_status` in `clients/tui/src/app/mod.rs` writes `server_search_status` while the search overlay is open and the status bar otherwise, so an action reachable from the overlay and from the list calls it.

## A centred overlay's bottom title gets only its inner width (2026-11-19, PERSO-218)

`title_bottom` has the width inside the overlay's border, 62 cells for the activity overlay on an 80-column terminal, and ratatui cuts a longer line.
A footer change is rendered at 80 columns in a test, as `clients/tui/src/ui/activity.rs` pins its 61-cell footer.

## An RFC 5530 response code reaches async-imap as text (2026-11-19, PERSO-296)

imap-proto 0.16 does not parse RFC 5530's codes, so `NO [AUTHENTICATIONFAILED] ...` reaches async-imap as `Error::No("code: None, info: Some(\"[AUTHENTICATIONFAILED] ...\")")`, while a code it knows renders parsed, `ALERT` as `code: Some(Alert)`.
`is_rejection` in `src/imap_client/mod.rs` matches the credential codes at the start of the info text, ignoring case, and takes `ALERT` or any other parsed code as saying nothing certain about the password.

## A body is stored as sent and cleaned where the daemon serves it (2026-11-19, PERSO-291)

A text/plain body keeps its blank lines in the store, and `mp_core::body::for_reading` drops the leading and trailing ones and collapses longer runs where the daemon hands it out: `message.get`, `message.search`, the server-search hits (`to_hit` in `src/daemon/methods/message_server.rs`), `view_markdown` in `src/store/read.rs` and the reply and forward quote in `mp_core::draft`.
The list snippet needs no such pass, since `snippet_for` in `src/ingest.rs` already collapses every whitespace run.

## A UID SEARCH with a literal needs its own sender (2026-11-19, PERSO-214)

async-imap's `uid_search` writes the whole command at once and cannot wait for the `+` continuation RFC 3501 requires before a literal's bytes.
A search carrying a UTF-8 literal goes through `uid_search_with_literals` in `src/imap_client/search.rs`, which waits for the continuation at each CRLF of the rendered search.

## Exchange IMAP refuses a UTF-8 search with BADCHARSET (2026-11-19, PERSO-214)

TUM's Exchange answers `SEARCH CHARSET UTF-8` with `NO [BADCHARSET]` on the first line, so the literal is never sent and no non-ASCII search reaches the server.
`src/server_search.rs` searches such a mailbox in the local store instead (`StoreFallback`) and tells the sink the store answered it and why, so the answer never reads as "nothing found" while the mail sits in the store.

## Publish a row's removal under the mailbox and uid it had before the move (2026-11-19, PERSO-286)

A move rewrites the row's uid to `-id`, so a removal read after the commit names a row no client ever listed.
`publish_departures` in `src/daemon/runtime/publish.rs` announces one `state.remove` per row by the mailbox and uid it had there, which is what a client's listing and search hits know it by.

## An empty attachment entry resolves to no path (2026-11-19, PERSO-215)

An empty path joined to a folder is that folder, so an attachment entry empty after trimming resolved to the drafts directory and a send attached the draft and its siblings.
`draft::resolve_attachment_entry` in `crates/mp-core/src/draft.rs` answers an `Option`, `None` for such an entry, so the send, `mp draft validate`, the send preview, the drafts mirror and `draft.attachments` each have to handle it.

## Build and test after every rebase (2026-11-19, PERSO-109)

A branch that rebases without a conflict can still fail to build when main changed a type it uses.
PERSO-286 changed the senders move's result to `Moved::Rows` while the PERSO-109 branch was open, and that branch's owed Inbox move had to be rebuilt on it.

## `daemon.status` says ready only once an account's start has committed (2026-11-19, PERSO-109)

The runtime table is filled before a startup start lifts the store methods' opening refusal, so `daemon.status` read an account as ready while those methods still answered -32006, and a client that waited for no account to be opening could still be refused.
`RuntimeTable::state_of` in `src/daemon/server.rs` reads a runtime whose startup start has not committed (`opening::is_starting`) as `opening`.

## A test copies `accounts/` only with no daemon holding a store (2026-11-19, PERSO-222)

A starting daemon deletes and recreates a store's `-wal` and `-shm` sidecars, so a copy of `accounts/` taken beside a live daemon can lose a file between the walk and the read.
`Pristine::take` in `tests/support/send_fixture.rs` refuses while an account's engine lock is held, waiting up to two seconds for a lock a forked child still shares, and the mutating parity harnesses stop the daemon before the copy.

## An EWS cancel and a reminder action need the item's change key (2026-11-19, PERSO-256)

TUM's Exchange takes an accept, a tentative or a decline naming the meeting by its ItemId alone, but refuses `CancelCalendarItem` without the ChangeKey (`ErrorChangeKeyRequiredForWriteOperations`) and answers `PerformReminderAction` without it with NoError and an empty `UpdatedItemIds`, changing nothing.
`src/calendar_backend/ews/write.rs` reads the current key with a GetItem first, and an answer that updated no item counts as a failure.

## GetUserAvailability refuses a time zone with both transitions on one day (2026-11-19, PERSO-256)

Exchange answers a TimeZone whose standard and daylight transitions fall on the same day with a SOAP fault, "The specified time zone isn't valid", so UTC goes out as Microsoft's own client sends it: two transitions on distinct days that change the offset by nothing.
Its merged free/busy view also counts a working-elsewhere block as free, so each slot is raised to the heaviest block of the detailed view over it (`calendar_freebusy::raised_by`, called from `src/calendar_backend/ews/freebusy.rs`).

## An EWS FindItem over several folders answers one response message per folder (2026-11-19, PERSO-256)

The invitation lookup by Message-ID over the Inbox and Deleted Items got two response messages from TUM's server and refused the answer as one too many, so an invitation mail never named its server event.
`found_ids` in `src/calendar_backend/ews/parse.rs` collects the ids of every response message in folder order and fails on a folder the server refuses.

## A derived index that counts "ever seen" cannot be rebuilt from a cache that forgets (2026-11-19, PERSO-237)

The contact index counted every message ever indexed, while a rebuild recounted from the messages still in the store, so the two disagreed after any delete.
`deleted_addresses` is filled by a delete trigger on the messages table, which catches every delete path, and is carried across a rebuild; deletes made before the table existed stay lost.

## A Graph removal by item id destroys an edit saved in place (2026-11-19, PERSO-182)

Outlook edits a Graph draft in place: the immutable id stays and only the `changeKey` changes.
So `permanentDelete` by id removes whatever version the item holds by then, including a save made after you last read it.
Read the item's `changeKey` first and skip the removal when it differs, then send `If-Match: W/"<changeKey>"` and treat 412, like 404, as "not removed" ([src/graph/drafts.rs](../src/graph/drafts.rs), `remove_draft_version`).

## UID-based code runs on Graph once each (id, changeKey) gets an increasing key (2026-11-19, PERSO-182)

The drafts mirror's push, reconcile and send guard speak IMAP UIDs, which name one immutable copy each.
Keying every `(immutable id, changeKey)` from an AUTOINCREMENT table makes an in-place edit look like a new, higher UID, and the code runs unchanged ([src/store/graph_draft_versions.rs](../src/store/graph_draft_versions.rs)).
Keep the key of each draft's first version beside it (`item_key`): a version newer than mp's push but belonging to a draft older than it is an Outlook save of the copy the push replaced, which needs a conflict copy, not a pull.

## Graph sets a message's internet headers only when it creates it (2026-11-19, PERSO-182)

Data a copy carries in custom headers (here the draft file in `X-Mailypoppins-Draft-Source`) cannot be updated by a `PATCH`, so a patched copy keeps the previous file and reads as edited elsewhere.
Replace the copy instead: create the new one from MIME, then remove the old version exactly.

## A guard that drops its bookkeeping before a remote removal must mark it instead (2026-11-19, PERSO-182)

The send guard deleted the draft's `draft_sync` row before claiming the server copy, so a claim that failed, lost its answer or was cut off by a crash left a retry with no row, and that retry claimed any copy it found, an Outlook save included.
Mark the row `claiming` and delete it only once the claim settles; a retry checks copies against the claiming row, and no copy at all means this machine's own earlier claim took it.
An answer proving another session removed the copy settles the claim too: put the row back as synced, or the retry repeats the other machine's send.
Claim the extra copies first and the copy the row names last, as a separate claim, so a stop on the way leaves the row naming a copy that still exists.

## A permanent refusal needs a retry key that covers what caused it (2026-11-19, PERSO-182)

An op the server can never take as it stands (a Graph copy above one request) is parked failed on its first refusal and is not retried for the same key.
The key must cover whatever decides the refusal: a copy's size depends on its attachments as much as on the draft file, so the key is the file hash plus each attachment's size (`draft_mirror::sized_push_key`).

## A thread-local test data dir does not cover code that opens a store by account name (2026-11-19, PERSO-182)

`send::tests::sending_a_reply_flags_every_local_copy_of_its_source` and `the_server_mailbox_list_is_deduplicated` open `<real data dir>/accounts/store.sqlite3` through `Catalogue::load(&AccountConfig::default())`, because their fixture sets no `TestDataDir`.
Opening a store whose schema is current writes nothing, so the file's mtime moves only when a new additive table or column lands.
To find such a test, run the lib test binary with `XDG_DATA_HOME` pointed at a scratch dir holding a copy of the store one table behind, and bisect by test path.

## SIGBUS from rustc or clippy-driver can be the disk, not the code (2026-11-19, PERSO-182)

On the home server clippy-driver died with SIGBUS on two integration tests, and it did so at a commit it had passed an hour earlier.
At the same time `journalctl -k` showed "critical medium error" read failures on nvme0n1.
`cargo clean -p mailypoppins` rebuilt the damaged artifacts, and check the kernel log before debugging the compiler.

## Find a test that writes into the real data directory by probing with XDG_DATA_HOME (2026-11-20, PERSO-329)

A test that resolves a store by account name without a TestDataDir on its thread opens <data dir>/accounts/<name>/store.sqlite3 in the user's real data directory; with an empty name that is accounts/store.sqlite3.
Opening a store whose schema is current writes nothing, so the leak shows only when a new table or column lands.
Run the lib test binary with XDG_DATA_HOME on a scratch dir seeded with a copy of the store one table behind, and bisect with --exact; the same probe also caught a test running zoxide against the user's real database.
`open_store` now refuses an empty account name under cfg(test).

## With no sync row, only a copy of this very text is this machine's to claim (2026-11-20, PERSO-327)

A draft with no draft_sync row (a rebuilt store, a push that never wrote its row) gives the send guard nothing to say which copy this machine last saw.
Claim only copies whose mp mark carries the local file's hash, and refuse any other copy with nothing removed; the reconcile recovers the row and the next send passes through it.

## When a rule rests on an unconfirmed client behaviour, make the wrong case cost a conflict copy (2026-11-20, PERSO-328)

On IMAP a newer copy without mp's mark beside the row's copy is read as an Outlook edit of an older copy, which is only right if Outlook removes the message it edits.
Built so that a client keeping the message it edits costs one redundant conflict copy and never lost text, with a live check to confirm the behaviour.

## async-imap drops the tagged status of most commands, so a server's NO read as success (2026-11-20, PERSO-210)

async-imap 0.11 drops the tagged status of FETCH, STORE, EXPUNGE, SEARCH, LIST, CAPABILITY and NOOP (parse_fetches, parse_expunge, parse_ids, parse_names, parse_capabilities, parse_noop stop at the tagged line), so a server's NO reads as an empty success; src/imap_client/checked.rs sends them over run_command and reads the status, and clippy.toml disallows the old methods.
A server may answer a FETCH with some messages and then a tagged NO (RFC 2180 4.1.2; Gmail's "Some messages could not be FETCHed"): Checked::uid_fetch_partial keeps those messages, since turning that NO into an error stops a sync at one unreadable message for good.
async-imap keeps a NO or BAD as "code: {code:?}, info: {info:?}" and displays it after "no response: "; src/imap_client/words.rs renders it as the server wrote it, code first, and the LOGIN refusal alone keeps the raw form that is_rejection and the login gate parse.
The checked commands read their own untagged answers and hand none to the session's unsolicited channel; only async-imap's own commands (SELECT, COPY, IDLE) still fill it, so a test of what is queued there must queue it through one of those.

## A refused delete has no rollback, so the daemon restores the copy its op resolved (2026-11-20, PERSO-210)

pending_ops::apply_delete removes the row and its blobs with Rollback::None.
The daemon restores that row before it answers, judged present by its mailbox and UID, and fetches the copy the delete op resolved (imap_client::fetch_resolved_copy over the op's ServerCopy, with resolve_copy's UIDVALIDITY and Message-ID rules and a Message-ID check on the bytes).
Never judge by Message-ID across the account, where a copy in Sent or a twin passes for the deleted row, and never fetch a stale UID, which may hold another message; a quick tick would reach only the newest QUICK_TICK_LIMIT UIDs.

## Wire tests over the fake IMAP and SMTP servers (2026-11-20, PERSO-210)

lettre's AsyncSmtpTransport::send_raw always writes CRLF.CRLF after the message, so bytes that already end in CRLF reach the server with one extra blank line.
The fake IMAP server's deliver() wakes the daemon's own INBOX watcher into a sync; a test that syncs the new mail itself uses deliver_unannounced, and one that needs mail the store lacks files it in a folder nobody idles on.
A send whose account has a drain already running returns before its Sent copy is filed ("another engine is draining"); a test counts Sent copies only once the outbox owes no APPEND (WireRoot::sent_once_settled).
The daemon starts no account runtime for an account without a store, so a test account needs store.sqlite3 created before the daemon starts.
send.outbox_retry's completed and deduped count every row the drain finished, not the retried one; a client speaks for the row only through state and partial.
mp-protocol result types are also built as struct literals in clients/desktop/src-tauri/src/fixture.rs, which builds only on the Mac: a new field needs those literals edited by hand, a check in a scratch crate under /var/tmp, and the binding regenerated with `cargo test -p mp-protocol --features ts --test ts_bindings -- --ignored export_bindings`.

## lettre bounds only the TCP connect, so the submission needs its own deadline (2026-11-20, PERSO-330)

lettre 0.11's AsyncSmtpTransport bounds only the TCP connect; bound send_raw from outside.
A send_raw dropped past the connect returns its connection to lettre's pool unbroken mid-conversation, and the pool's teardown sends QUIT and awaits the reply with no deadline in a spawned task, so never reuse a transport after a cut.
lettre raises a failed lookup, a refused or timed-out connect and a failed TLS handshake (an untrusted certificate) all as "Connection error", never is_tls(), and only before MAIL FROM; a connect timeout is also is_timeout(). Walk the source chain for the io::Error to tell them apart.
No search runs before an SMTP re-send: mp outbox retry re-submits every outstanding recipient, and the Message-ID search on the APPEND path prevents only a second Sent copy, not a second delivery.

## Whether a retry may deliver twice is stored, never read from the reason text (2026-11-20, PERSO-330)

The outbox envelope records delivered, rejected and unsent recipients; a no-verdict recipient and a 4xx one are both just outstanding, so whether a retry may deliver twice is decided from unsent and the submission marker, never from last_error text.
A wire flag a client words from belongs in the daemon's answer, not in the client's reading of a reason string: the server's own words land in that string.
An envelope line that describes one submission pass carries that pass's marker (unsent-at:) and counts only while it equals the row's current submission_started_at: an older build's retry clears the marker and keeps the envelope, so an untied line would outlive its pass.
An additive bool member whose usual value is false can be sent only when true (skip_serializing_if = "std::ops::Not::not"), which keeps every pinned JSON shape and makes the ts-rs binding optional; a member whose absence must keep an older daemon's behaviour gets a serde default of that behaviour, true where true warns.

## clippy --workspace lints only the test-support side of a cfg split in mp-tui (2026-11-20, PERSO-332)

cargo clippy --workspace --all-targets turns the test-support feature on in mp-tui, so the non-test branch of a cfg(any(test, feature = "test-support")) split is only linted by cargo clippy -p mp-tui --lib.

## A refused FETCH names no message, and giving up on one touches three walkers (2026-11-20, PERSO-333)

- An IMAP `NO` to a multi-UID FETCH names no message: Gmail's "Some messages could not be FETCHed" and an outage's bare NO both leave the client to find out which, so a refusal is only pinned on a UID by a FETCH of that UID alone.
- A UID given up on (#0074) must be counted as covered by the arrival coverage as well as left out of the body download; skipping it from the download alone makes it an undownloaded arrival again and re-locks the prune.
- Anything that walks a mailbox by UID behind the arrival mark (the hook cursor) passes a given-up UID while it has no row, so it has to remember it as owed; holding the mark below it instead stalls that walker for good behind a message that may never come.
- `MAX_INGEST_ATTEMPTS` counts passes, and the IDLE watcher runs a pass per arrival, so a failure counts only `FAILURE_SPACING_SECS` after the last counted one; without that, three passes in a minute give up on a message a passing refusal or a briefly locked store kept out.
- `mp sync` is always `sync.quick`, whatever its `-n`; only the TUI's and the desktop app's full sync reach an uncapped pass, and a status-only folder's window caps even that.

## An account with a server gets a drainer that drains 1.5 s after start (2026-11-20, PERSO-331)

- A local-only account gets no drainer, so moving a fixture account onto the fake servers sends its seeded queued rows in the background 1.5 s after the daemon starts, and even an empty outbox costs that drain its engine turn.
- A test waits for the drainer's "[drainer] published <account>" log line (`WireServers::await_startup_drain`), then sets up the servers, and counts only its own Message-IDs.
- lettre words a server refusal as "permanent error (550): <text>" or "transient error (451): <text>", and a hang-up after DATA as "response error: incomplete response".

## Over the wire, only a refused login fails a whole SMTP submission (2026-11-20, PERSO-331)

- A 421 greeting, a refused connection or a failed TLS handshake becomes a verdict per recipient, and submit returns Ok; only a login the server refuses (535, or 5.7.8) makes `send_durably` return an error, with the row queued and no attempt spent.
- A test of the error path (`Reach::after`, `Reached::after`, `still_pending` in `src/daemon/methods/calendar.rs`) refuses AUTH, and asserts a wording only that path gives, since "waits in the outbox" appears in both renderings.
- The refusal enters the login gate, so a second submission in the same operation fails without dialling, with the gate's "(the server refused this password earlier ...)" appended.
- A migrated test that still passes may no longer run the branch it was written for: after moving a row to another fake, break the branch on purpose and see the row fail.

## Showing the messages given up on made stale failure rows visible (2026-11-20, PERSO-334)

- The daemon's runtime tick calls `run_sync` directly and only `mp sync --mailbox` and first syncs go through `run_sync_guarded`, so anything every pass must report belongs in `run_sync` itself.
- `#[ts(optional)]` refuses a `Vec`; an array that is absent when empty is `#[serde(default, skip_serializing_if = "Vec::is_empty")]` plus `#[ts(as = "Option<Vec<T>>", optional)]`, and only `cargo test -p mp-protocol --features ts` builds it: workspace clippy and tests never enable the feature.
- A row keyed by a server UID that only a success deletes outlives the message once the server stops listing it; anything a client is shown from such a table needs a cleanup on a whole, trusted listing (the prune's gate), and the catalogue refresh may drop only the rows of folders out of policy, never those of a folder the last LIST merely left out, which is missing and comes back with its cursor.
- `Catalogue::find` falls back to missing folders, so a hook on a folder the server left out of one LIST keeps scanning it; anything the scan reads for that folder must survive the missing period.
- A Graph store UID is a 63-bit hash that `JSON.parse` rounds above 2^53: never put it on the wire for a client to show or key on.
- A Graph message given up on is only downloaded again on a full sync: once it stops owing a write the delta token is minted, and quick passes walk only changed messages.

## lettre joins a multi-line SMTP reply itself from 0.11.23 on (2026-11-20, PERSO-336, PERSO-338)

- lettre 0.11.23 joins a multi-line reply with spaces and keeps its repeated enhanced code once, and 0.11.24 accepts a bare code such as `550`, so use the reply's text as it comes; 0.11.19 glued the lines with nothing between them and read a bare code as no verdict.
- Render an SMTP error from `status()` and `source()`, never from lettre's Display, and classify from the code and the server's text, never from the rendering.
- lettre 0.11.24 adds no CRLF after a message that ends in one, and mp's lettre-built messages always do, so the server's data equals the built bytes.
- `git stash push -- Cargo.lock` runs a new test against the old dependency without touching the code.

## A coalesced change moves to the tail, so it must not cross a lifecycle event (2026-11-20, PERSO-337)

- A Replace merged into a queued one takes the newer revision and moves to the tail; a lifecycle event queued between the two (`config.changed`) was then read before the state committed ahead of it.
- The swap's own first sync commits a second state for an added account within a millisecond, so the merge needed only a slow connection writer: about 1 in 430 runs under a load average of 80.
- To find such a race, loop the test six at a time beside a busy suite, and log revisions on both the commit side and the client side.

## A calendar-only account is local-only for mail and still has a server (2026-11-20, PERSO-318)

- `is_local_only()` is true for an account with a `calendar_backend` and no mail server, so every sentence and gate written for "no server" has to ask `syncs_only_a_calendar()` first.
- `password_from` takes only imap or smtp, so a calendar-only EWS account stores its password under the imap key.
- A calendar failure is the tick's own error only on a calendar-only account; on a mail account it stays a log line and changes neither the tick's outcome nor the backoff.

## A cancel has to stop the tick the pass joined (2026-11-20, PERSO-321)

- A sync that joins an account tick already running used to ignore its own cancel, so the operation read `cancelled` while the tick ran on; a joiner's cancel now sets the tick's stop flag, and a tick a stop ended (`TickOutcome::stopped`) commits no `sync.completed` and cancels every pass awaiting it.
- Whatever the scheduler reads after `AccountRuntime::ran_a_body()` (`backlog_owed`, `completed_ticks`) has to be final before that call: it wakes a scheduler that may run on another thread at once, and a backlog cleared after it let a tick fire seconds after a user's cancel; the window has no await point, so no test pins it.
- A calendar-only account's tick is the calendar sync alone, which asks no `Stop`: a cancel of its pass settles the operation but not the work, so a client's line for it says it stopped waiting, never that the sync was cancelled.
- With `MAILYPOPPINS_DAEMON_FAKE_COMMIT_HOLD` set, every `sync.quick` or `sync.full` that runs a tick itself waits at its second mailbox for `<method>.release`, up to 10 s; a test that starts one more sync after the held one writes the release file first.
- A desktop reducer module that imports anything reaching `@/lib/commands` hangs vitest at collection with no output, through the loop pending, commands, the mocked `@/lib/tauri`, `fixture/backend`, `app/outbox`, pending; keep text the reducer needs in a module with no command imports.
- A CLI that must catch ^C from its first call registers `tokio::signal::unix::signal(SignalKind::interrupt())` up front, since `tokio::signal::ctrl_c()` listens only once first polled.

## An unparsable IMAP answer prints twice through anyhow (2026-11-20, PERSO-323)

- async-imap reports an unparsable answer as an `io::Error` reading `{nom_error:?} during parsing of {text:?}`, which anyhow's `{:#}` prints twice; reads of the server's answer go through `imap_client::words::in_server_words` or `server_words`, and the fake IMAP server's `garble_idlers` and `garble_next_select` reproduce it in a daemon test.

## A command that resolves first must readdress the copy it resolved (2026-11-20)

- `mp mail export` and `mp attachment save` resolve a selector with one call and address the row again with a second, phrased in the selector the first answered; an answer that dropped a twinned copy's UID made the second call ambiguous where `mp mail show`, a single call, was not, so every single-row answer carries `selector::of_row`, the UID-qualified selector a listing prints for a twin.
- A server search hit is resolved by Message-ID, which every copy shares; picking the first row by `(mailbox, uid)` named the Inbox copy of a hit in Sent, so the row in the hit's own mailbox comes first, matched by that mailbox's store key (`sent`): a search target's `label` is the sidebar's (`Sent`), and a test that hands `to_hit` the store key as its label passes while every real search misses.

## A whole-account pass belongs in the tick, bound and all (2026-11-20)

- `sync.quick` with a `limit` went through the runtime tick, which took `QUICK_TICK_LIMIT`, so `mp sync -n N` over a whole account silently ran the newest 100; routing it to the guarded pass instead skipped what only the tick does (the calendar sync, the drafts reconcile, the backlog flag) and ran a second pass beside a tick in flight, so the tick takes the caller's bound (`AccountRuntime::tick_until`'s `limit`, the scheduler and the watcher keep 100).
- A pass that joins a tick in flight gets that tick's bound, reported as `TickOutcome::limit`; `sync.quick` and `sync.full` answer `joined: {limit}` only when that bound is smaller than the one asked for, and `mp sync`, the TUI and the desktop say so in one line; a joined pass carries the outcome of the tick it joined, which only that tick's runner publishes as `sync.completed`.
- A tick's bound and its time limits go together: the scheduler's quick tick spends the body-fetch deadline and a Graph ceiling of 20 deadlines, which cut a `-n 150` pass at 60 messages; `tick_time` decides the IMAP budget and the Graph ceiling from the kind and the bound in one place, and a bound above `QUICK_TICK_LIMIT` carries neither.

## "Run it again" is advice only for an idempotent command (2026-11-20)

- A daemon that went away mid-operation may have finished the part that reaches someone else: `event.respond`, `event.update` and `event.cancel` mail the organizer or the attendees, and `hook.replay` runs a hook whatever its cursor says, so their exit-4 line says how to check (`mp sync` then `mp event show`, `mp outbox list` for an `imip:` event, `mp hooks list`); sends are safe to rerun only because the outbox refuses a second submission of a draft.

## A closed stdout is a println panic in Rust (2026-11-20)

- Rust starts with SIGPIPE ignored, so `mp ... | head` panicked in `println!`; resetting SIGPIPE to its default would also make a write to a daemon socket that went away kill the client without a word, so `main` keeps it ignored and its panic hook ends the process by SIGPIPE only for `std`'s "failed printing to stdout/stderr" panic carrying EPIPE; `mp daemon run` keeps the default hook, since a failed print in one task must not end the daemon.

## A joined, sliced or stopped sync has to say what really happened (2026-11-20)

- A joiner must keep the outcome it reports and skip only the commit: clearing `sync` to avoid a double `sync.completed` left the joined pass's own client with nothing to print and `mp sync` exiting 0.
- A join must not hand a weaker pass to a stronger request: a full sync that joined the watcher's quick tick reported "succeeded" with the older bodies unfetched, so a full request now waits for a quick tick and runs its own.
- The IMAP body budget counts network time only, so it does not bound wall time on a fast local server (Proton Bridge: Archive 207 s uncut). On a full pass it left bodies below every later quick window, where no quick sync would ever fetch them.
- Releasing an async turn between slices is safe only once the slice's results are out of shared state: a drain in between calls `TickReport::reset`, which would wipe the tick's partial result and failed-mutation count.
- A body run in turn-releasing slices has to ask its stop again once it has the turn back: a cancel that landed while a send held the turn otherwise cost a whole slice's login, listing and drafts reconcile.
- `daemon.shutting_down` names no operation, so a follower that filters by operation id never saw it, and treated the cancel the stop caused like a user's.
- A client's "the daemon is stopping" flag has to be read before the next bootstrap clears it: the TUI's `watermark` and the desktop's `bootstrapModel` reset it, and an orphaned sync is only found during that same bootstrap; with no daemon coming back there is no bootstrap, so the TUI says it at the disconnect.
- A connection the daemon closed without announcing its stop is no proof the sync died: a reconnect to the same instance still delivers its end, so a client may only call a sync dropped once a snapshot from a new instance shows the old one is gone, which is when the desktop's Rust layer gives up on its pending operations too (PERSO-341).

## A selector that names one stored row comes from of_row (2026-11-20, PERSO-340)

- Every answer that names one stored row takes its selector from `selector::of_row` (a listing from `Selector::for_listed` over its twins); the bare `Selector::for_message` names every copy of a Message-ID in its mailbox, and `tests/architecture_boundaries.rs` fails on any call of it outside `FOR_MESSAGE_SITES`, where each kept site (the selector module, a fallback after a failed twins probe, a test oracle over rows with no twin) carries its reason.
- A test that needs two copies of one Message-ID in one mailbox cannot ingest it twice, since ingest rebinds the second UID onto the first row: use `ingest::ingest_twin` in unit tests or `read_fixture::ingest_copy_of` in integration tests.
- Where the selector feeds a log line or a best-effort field (hook payload, sent copy, calendar view, restore), a failed twins probe falls back to the bare selector with a warning; where it is an RPC answer, the probe's error is the answer.

## A test's closed port has to stay bound (2026-11-20, PERSO-342)

- A test that needs a localhost port nothing listens on holds a `ClosedPort` (`tests/support/closed_port.rs`): a socket bound without `SO_REUSEADDR` and connected out to a listener of its own is refused at once and never handed to another bind of port 0, whereas a port bound and dropped goes to the next fake that binds port 0, which then answers the connect. Why it connects: see "Loopback sockets differ on macOS" below.
- A flaky "refused" test that fails with the send delivered, and a neighbour fake counting one message too many, is this race and has nothing to do with timing; the log of the failing run names both tests.
- A deadline test pauses tokio's clock only once the fake has fallen silent (greeting, AUTH or message recorded), so no bytes are in flight when time stops; the idle runtime then jumps to the earliest timer, and a hang guard started before the pause still fails the test.

## xterm's WebGL renderer and a unicode-range web font (2026-11-20)

- xterm.js's WebGL renderer draws text on a canvas, which never starts the download of a `unicode-range` web font, and caches each glyph in its texture atlas: load such a font yourself with `document.fonts.load('<size>px "<family>"', <a character in its range>)` and call `term.clearTextureAtlas()` once it resolves, or the glyphs drawn before it stay blank.
- The WebGL addon shares one atlas among the terminals of one font, size and palette, and `clearTextureAtlas` resets only the calling terminal's model, so a pane that clears it under another open pane garbles that pane's unchanged cells: clear only when the font arrives during the pane's life, with every waiting pane clearing in the same microtask batch (`symbolsFontArrival` in `terminalTheme.ts`).
- In the desktop's vitest setup, `@/lib/tauri` is mocked by a factory that imports the fixture backend, so a module the backend imports must not import `@/lib/commands`: the circular import hangs every test file at collection with no error; pure rules go in a command-free module under `src/lib/`.

## A flattened protocol type leaves the desktop's gui bindings stale (2026-11-20)

- A desktop `gui/` binding that flattens a protocol type (`LocalSearchHit` flattens `MessageListRow`) goes stale when the protocol type gains a field, and only the desktop crate's `generated_bindings_are_current` notices: after an `mp-protocol` change, run the whole of `pnpm gen:types` in `clients/desktop`, not only the `mp-protocol` export.
- The desktop crate sits outside the workspace, so `cargo test --workspace` never builds it: a change that touches the desktop's Rust or what it imports also runs `cargo test` and `cargo clippy --all-targets -- -D warnings` in `clients/desktop/src-tauri`, where three test failures and a lint had gone unnoticed.

## A calendar test seeded relative to `Utc::now()` fails only on the weekdays its offsets cross (2026-11-21)

`the_layouts_ask_calendar_view_for_their_days` seeds its meeting at today + 2 and expected `w` to ask for today's week, so it passed Monday to Friday and failed every Saturday and Sunday.
`w`, `d` and `a` (`calendar_set_layout`) re-anchor on the day under the agenda cursor, which opens on that meeting, so the expected days must come from the cursor's entry, not from today.
The TUI has no clock seam (`CalendarView::default`, `App::load_calendar` and the `t` key read `Utc::now()`), so a fixture placed N days out must derive every expected date from the seeded day.

## The test suite on macOS (2026-11-27)

- native-tls 0.2.14 imports every PKCS#12 identity on macOS into one temporary keychain per process and drops its lock before the import, so two fakes starting at once fail with `OSStatus -26276` (7 of 8 concurrent loads in a probe).
  The fakes load a PEM identity with `Identity::from_pkcs8` instead, which builds a keychain per call; native-tls 0.2.15 and later hold the lock, but also raise the default minimum TLS version to 1.2.
- A fake built its acceptor on its own server thread, so a failed load left a port nothing answered on, and the test failed later on a refused connect; the fakes now build it in `start()` and the test fails on the load itself.
- macOS's default open-file limit of 256 is too low for `cargo test --lib`: the TUI tests fail with "Too many open files" until `ulimit -n 8192`.
- A suite that runs the parity oracle (`tests/support/parity.rs`), such as `tests/daemon_admin_slice.rs`, builds it from the `pre-daemon` git tag, so it fails in the Amp cloud Mac's mirror, which is no git checkout, unless `MP_ORACLE_BIN` names a built oracle.
- CI's clippy runs the newest stable Rust, which can deprecate what an older local toolchain still accepts: Rust 1.99 deprecates `Atomic*::fetch_update` for `try_update`, which 1.96 already has.

## Loopback sockets differ on macOS (2026-11-27)

- A SYN to a localhost port bound and never listened on is refused at once on Linux and dropped on macOS, where the connect waits out its timeout ("the SMTP server did not answer in time").
- A listener with a full queue is the opposite: Linux drops the SYN, macOS resets the connect, and `listen(0)` queues `kern.ipc.somaxconn` (128) connects on macOS.
- So `ClosedPort` connects its bound socket out to a listener of its own: with a peer, no incoming SYN matches it, and both systems refuse at once.
  A socket connecting to its own port, the obvious way to give it a peer, is `EINVAL` on macOS.
- macOS lets an explicit bind with `SO_REUSEADDR` take a port held that way, but its bind of port 0 never hands the port out (measured on macOS 27 by holding every other ephemeral port), and port 0 is how every fake gets its port.
- `black_holed_port` in `src/send.rs` is a bound, unlistened socket on macOS and a filled `listen(0)` queue elsewhere; each checks that a connect to it times out before it returns.

## A prompt read from a pipe has to stop at the end of stdin (2026-11-27)

- `read_line` answers `Ok(0)` at the end of stdin, which reads as an empty line: `mp config init` (and `mp config add-account`, which runs the same wizard) fed by a pipe that ran out took it for Enter at every prompt, so a refused probe's "Retry? [Y/n]" retried for ever and the client probed the daemon until its logs rotated.
- Every wizard prompt now reads through `read_answer` in `src/config_cmd/init.rs`, which fails at the end of stdin, and `yes_no` answers no there; `a_wizard_whose_answers_run_out_stops` in `tests/secrets_smoke.rs` hangs past its deadline without it.

## The parity oracle is built online, or a fresh registry cannot build it (2026-11-28)

- `tests/support/parity.rs` built the `pre-daemon` oracle with `cargo build --offline --locked`, which needs every crate of the tag's lock already in the registry; a machine that once built today's tree has them, a CI runner restoring only today's lock does not.
- Since the lettre bump (bc3e84f8, 2026-11-20) the tag's lettre 0.11.19 needs `chumsky`, which today's lock no longer pulls in, so every CI run failed 52 tests of `tests/daemon_admin_slice.rs` with "no matching package named `chumsky` found", and `cargo test` stopped there without running the suites after it; the home server passed on its cached oracle.
- The build now runs without `--offline`: `--locked` downloads only the missing crates, and with a warm registry it touches no network (checked with `CARGO_HTTP_PROXY` on a closed port).
- To reproduce a CI-only oracle failure, run the parity test binary with `HOME` and `CARGO_HOME` pointing at empty directories, after `CARGO_HOME=<that dir> cargo fetch --locked` in the repository, and `RUSTUP_HOME` left at the real one.

## The release builds musl with cross, and a .deb wants Suggests, not Recommends (2026-11-28)

- taiki-e/upload-rust-binary-action builds `x86_64-unknown-linux-musl` on the x86_64 gnu runner with `cross` (`+ cross build --release --bin mp --features vendored-openssl --target x86_64-unknown-linux-musl` in the v0.12.0 log), so the job's former `musl-tools` install went unused; the binary still lands in the host's `target/x86_64-unknown-linux-musl/release/`, where `cargo deb --no-build --target x86_64-unknown-linux-musl` picks it up.
- cargo-deb 3.8.0 always writes a `Depends` line, empty for a static binary (lintian `empty-field`); `$auto` gives the same field plus a warning.
- On a minimal Debian, `Recommends: xdg-utils` makes apt install about 146 packages through xdg-utils' own recommends; `Suggests` keeps `apt install ./mailypoppins_amd64.deb` to one package.

## Exchange calendar behaviour seen in the live checks of 2026-11-28

- Exchange 2019 ignores a `t:Body` on `CancelCalendarItem` and mails the attendees the event's own description; the cancel's text is its `t:NewBodyContent`, after the `ReferenceItemId` (checked live: the attendee's "Canceled:" mail carries the comment since then).
- Exchange's calendar processing moves a superseded iMIP `REQUEST` from TUM's Inbox to Deleted Items once a newer version of the same invitation arrives, so the store's Inbox row of the older version vanishes on the server; the prune's age guard (`prunable_uids` in `src/ingest.rs`) keeps a row dated in the last few minutes for one more sync cycle, so a manual `mp sync` right after shows it still, and the next scheduled pass drops it.
- Exchange's IMAP shows a calendar item deleted into Deleted Items as a placeholder mail "Retrieval using the IMAP4 protocol failed …".
- Exchange writes every `RECURRENCE-ID` of a series in the TZID form of its `DTSTART` (`RECURRENCE-ID;TZID=W. Europe Standard Time:20270128T030000`), never in UTC.

## The outbox retry of sends that never reached the server (PERSO-330, 2026-11-28)

- Before PERSO-330 no production path published `Change::OutboxCounts`: the `outbox:<account>` that a command lists in its `affected` resources is dropped in `src/daemon/server.rs`, so no open client heard that a drain sent or parked a row. Client-visible state is published through `CanonicalState::apply` (`publish_changed_counts`, and `publish_changed_outbox` in `commit_outcome` for the syncs a client asks for), never through `Outcome::command`'s `affected`.
- A pass that runs outside the account's turn (`mp outbox retry`, a guarded `mp sync --mailbox`) can submit a row between another pass's sweep and its submission, so a resume reads the row again once it holds the send slot and decides on that copy, never on the sweep's: the stale copy still listed a recipient who had taken the message.
- A server out of reach is out of reach for every recipient and every queued row of the account: each dial waits out its own 30 s connect timeout inside the account's turn, so the first Unreached verdict now stands for the rest of the pass.
- ts-rs exports no constants, so a TypeScript copy of a Rust constant (`UNREACHED_RETRY_HOURS`) needs a test that reads the Rust source.

## CalDAV behaviour seen against OVH Zimbra (PERSO-257, 2026-11-29)

- Zimbra drops a meeting marked `STATUS:CANCELLED` without telling anybody, so a cancel writes its comment as a plain `COMMENT` and then sends the `DELETE`; the `CANCEL` Zimbra builds from the removal carries the comment.
- Zimbra mails the attendees a `CANCEL` for an organizer's `DELETE` even with `Schedule-Reply: F`, which RFC 6638 3.2.1.3 limits to an attendee's removal, so "a delete tells nobody" holds on a scheduling server only by refusing the delete of a meeting the user organizes.
- Creating an override only to carry a cancel comment makes the server mail an update before the cancellation (Zimbra sent a `REQUEST` and two `CANCEL`s), so the comment goes into an override only when the series already holds one.
- Zimbra ignores `If-None-Match: *` on a `PUT` but honours `If-Match` with a 412, so a create's retry has to name the same resource rather than rely on the header.
- Zimbra turns a cancelled override into an `EXDATE` itself and sends no update for a change of the description alone.
- Two changes to one series a few seconds apart produced one `CANCEL` and no `REQUEST` for the second change; leave time between live writes when counting the mails they send.
- The `icalendar` crate (0.17) is unsafe for a round trip: it unescapes text and drops parameter quotes, so the CalDAV backend reads and writes a resource through its own lossless content-line tree (`caldav/ical.rs`).
- A CalDAV write has to resolve a `TZID` exactly as the reader does, the host-zone fallback for an unknown name included; otherwise its `EXDATE` or `RECURRENCE-ID` misses the occurrence by the zone's offset, and the server still answers with success.
- A 401 is a refused password only when its `WWW-Authenticate` offers the scheme the client sent (Basic); a server that takes Digest alone must not trip the login gate, which would also hold an IMAP login sharing that user and password.
- A `--profile` daemon used for a live run stops 60 s after its last client leaves, and when its binary is rebuilt, so a live check that spans a rebuild starts the daemon again.

## Scheduling for a CalDAV server that leaves it to the client (PERSO-348, 2026-11-29)

- Who may send an organizer's iTIP message is what the held copy says: its `ORGANIZER`, or the `SENT-BY` that copy's `ORGANIZER` carries. A `SENT-BY` in the incoming message is the sender's own claim and counts for nothing, and the `From` must name exactly one mailbox. The pass that writes server state and the newer-mail view share one predicate (`calendar_sync::mail_sender`, `organizer_mismatch`); the fold that shows `imip:` rows checks no sender, since mailing lists and calendar services rewrite `From`, and the store keeps no `Sender` header.
- Competing iTIP messages have to be keyed by who speaks (the organizer they name): otherwise a rival's higher-`SEQUENCE` message, refused downstream and marked handled, blocks the genuine one for the rest of the daemon run.
- RFC 5545 lets a message list its `VEVENT`s in any order, so an iTIP message is read from its master when it has one; reading the first `VEVENT` turned a series update listing one exception first into an occurrence update that left two masters, and answered a whole series for one occurrence.
- A backend owes an iMIP mail only after the server took the write, so the daemon mails what is owed before passing on the backend's error; otherwise a failing read-back `GET` strands the message.
- A create retry that finds its event in the cache cannot tell from the event whether the invitation left: it reads the outbox row under `calendar-create:<transaction id>`, recipient by recipient (the outbox's draft key works as a send-once key for a message built from no draft).
- `Option::max` ranks `Some` above `None`, so comparing versions across backends where one names no `SEQUENCE` (Graph, EWS) has to require every copy to name one.
- A path that answers from the cache decides from the configuration which backends need a connection: connecting a Graph backend fetches a token, which may need the network.
- Radicale's `calendar-user-address-set` holds only the principal href and no `mailto:`, so mp recognises the user there through the CalDAV username alone; it also names no schedule outbox, and it reorders a resource's properties on `PUT`, so a check compares the property set of a resource another client wrote, not its bytes.
- On a server that does not schedule, mp's own iTIP mails land in Sent and the agenda reads them as invitations the user organized; the server copy hides them only while its `SEQUENCE` is at least the mail's, so a `REQUEST` goes out at the resource's own `SEQUENCE`, never one above.
- A live check can forge an iTIP mail without writing from another account: attach a hand-written `.ics` to a draft the account mails to itself, since mp reads an attachment named `*.ics` as an iMIP payload.

## Proton Mail Bridge misses non-ASCII words in encoded headers and names itself only in its greeting (2026-11-30, PERSO-324)

Bridge accepts `SEARCH CHARSET UTF-8` and answers `OK`, but `SUBJECT für` finds nothing where `SUBJECT Neuigkeiten` finds "Neuigkeiten für Sie", whose Subject is RFC 2047 encoded: no refusal reaches mp to fall back on.
Bridge listens on `127.0.0.1`, so no host name tells it apart; its greeting does (`* OK [CAPABILITY ...] Proton Mail Bridge 03.27.01 - gluon session ID 12339`), which `ImapStream` in `src/imap_client/mod.rs` now keeps, read before STARTTLS or recorded from the first line on an implicit-TLS port.
The daemon answers such a query from the store before asking the server (`StoreFallback::store_first` in `src/server_search.rs`).

## A Graph item's changeKey moves with every attachment added (2026-11-30, PERSO-326)

The drafts mirror keys each Graph draft version by `(id, changeKey)`, and a large draft's copy is built in several requests: the create from MIME without its largest attachments, then one POST or upload session per file.
Each attachment added gives the item a new `changeKey`, so the version the create answered with is stale by the time the copy is whole.
Keyed with it, the next reconcile sees a version the mirror never wrote and pulls the copy back over the file as an Outlook edit (a test mutation showed `pulled: 1`); the copy is keyed with the `changeKey` read after the last upload instead (`GraphDraftsFolder::finish_copy`).

## Remote images follow `[reader] remote_images` in every rendition (2026-11-30, PERSO-352, PERSO-353)

- A browser enforces a `Content-Security-Policy` response header and a meta tag together, so an image loads only when both allow it. The desktop reader serves a rendition itself and therefore builds the header and the meta from one reading of the key (`reader::remote_images`), replacing the meta the daemon wrote.
- A refused `config.reload` keeps the daemon's previous configuration, this key with it. No client reads `config.toml` for the policy: the desktop app serves a rendition under the `remote_images` its `message.html` or `draft.html` answer names (PERSO-386), and the TUI writes the file of a server-only search hit under the value the daemon's `config.get` serves (PERSO-407), each strict when the daemon names none.
- `inject_csp_meta` strips the sender's CSP meta tags and its `<meta http-equiv="refresh">` tags. The refresh stripping ran to its fixpoint and the CSP stripping ran once after it, so a refresh tag written around a CSP tag came out whole and a CSP tag written around another left a second policy tag; the two now alternate until neither finds a tag, for at most eight passes that remove one, after which every `<meta` left in the mail is written as text (PERSO-354).
- A Vite `?raw` import of a file outside the project needs that file's directory in `server.fs.allow` (`clients/desktop/vite.config.ts`): Vite checks the id with its query, which no file entry matches.

## A config edit changes a folder's store key, and nothing moved its rows (2026-12-01, PERSO-292)

A folder's store key is its server name until config gives it a role, and the catalogue derives keys at read time, so `[accounts.mailboxes.archive] server = "Archive1"` turned the key `Archive1` into `archive` with no listing change and no rename for `follow_rename` to see.
The 84 rows synced under `Archive1` before then sat under a key no folder carried: never synced, pruned or shown, and duplicates of the role's own rows.
Each listing now moves the rows of a key no folder carries to the listed folder whose server name it is (`catalogue::discover::follow_rekeys`, over the same `rekey` a rename uses).

## Stripping to a fixpoint is quadratic on hostile input: count the passes, fail closed, memoise every place overlapping scans meet (2026-12-01, PERSO-354)

`inject_csp_meta` removed refresh and CSP meta tags until neither stripping found one, and each pass peels one layer of `<me<meta ...>ta ...>`, so 16,000 layers (864 kB) took 16 s in a release build.
`strip_refresh_and_csp_meta` now allows eight passes that remove a tag (`META_STRIP_PASSES`).
A mail still shedding a tag in the eighth gets the `<` of every remaining `<meta` written as `&lt;`, which leaves no meta tag and can assemble none.
That turns the UTF-8 declaration each caller wrote with `ensure_utf8_charset` to text as well, so `inject_csp_meta` writes one of its own after the policy for such a mail, both at the very start and ahead of a doctype: a browser reads only the first 1024 bytes for a declaration, and the sender chooses how long the doctype is.
Such a mail is laid out in quirks mode.

One pass was quadratic too, twice over.
An unquoted attribute value ends at the next whitespace or `>`, so in `<meta/x=` repeated without whitespace every value runs to the end of the mail: `MetaScanMemo` remembers where each walked value ends, and `is_refresh` reads a value only as far as the first character that settles the answer.
Those values then all end at the same place, and a run of whitespace or `/` after it was walked once per tag (10 s for 640 kB) until the scan looked up and remembered the place where the separators start as well as the attribute name after them.
The memo is keyed by position in the state "before an attribute name".
`test_scan_meta_attrs_answers_the_same_whatever_was_scanned_before` compares a shared memo with an empty one and is the only test that catches a wrong index there.

A timing test that compares N with 16N catches each of these in a debug build, where an absolute ceiling would not: the ratio stays near 16 where a quadratic gives about 256.
It only covers shapes someone thought of.
Such a ratio fails falsely under load that comes in bursts, because the small run fits between two bursts and the large one cannot (66.7 against a threshold of 64, once in six runs).
The tests measure a shape over the limit again and fail it only when three measurements in a row are over; a quadratic scan measured 154 to 366 at every one.

A test that takes its expected output from the code under test passes a fault both sides share.
`crates/mp-core/tests/fixtures/inject_csp_meta_at_307d2565.txt` holds 230 mails with the renditions the commit before the change gave them, and the doc comment of `test_inject_csp_meta_gives_what_main_gave_below_the_pass_limit` says how to write them again from that commit.
One kind of fault cannot show there: `strip_meta_refresh` skips to the end of a refresh tag it removes, so no later scan reads a memo entry that says refresh, and a wrong flag in the memo changes no rendition.

## New mail is judged at the pass that first sees a message, and a late write needs that answer stored (2026-12-01, PERSO-335)

- Both new-mail rules compare a message with what the account held before the pass, and the pass that fails to write a message moves that bar past it. The IMAP cursor's `last_uid` is the highest UID the pass downloaded, written or not, and on Graph a newer message written beside the failed one raises the newest held date. The pass that writes the message late therefore reads it as old, so the answer is stored at the first failure (`ingest_failures.was_arrival`) and handed to the pass that writes the message.
- The arrival mark waits below a failed message, but it gates the prune and the hook cursor only. The notification reads `last_uid`, which is why PERSO-333 fixed the hooks of a late-written message and left its notification missing.
- The first answer stands because it is written by its own `INSERT ... ON CONFLICT DO NOTHING` ahead of the failure count (`ingest::remember_failed_arrival`), and the upsert of `record_ingest_failure` never names the column. A `COALESCE` in that upsert would fill the `NULL` of a row an older build wrote with a later pass's reading.
- `DELETE ... RETURNING was_arrival` hands the answer over with the row, so one pass holds it. A second download of the written message finds no failure row and updates the row the store holds, so nothing is announced twice. From there the answer is as durable as an ordinary arrival: it sits in the pass's `new_inbox_mail` in memory, and a daemon restart before the judges are done drops it.
- A backend that tells new mail by date can judge a failed message only when the pass holds its `Date:`. A refused body and an unparsable one carry none, so their row holds `NULL` and the late write stays quiet. Graph hands the engine parsed messages, so only the fake backend reaches this case today.
- Whether a new column needs a schema bump is read from what a rebuild carries. `src/store/rebuild.rs` carries the outbox, the Graph cleanups, the calendar visibility, the reminders and the deleted addresses. `ingest_failures` goes with the cursors and the messages its answer is relative to, and the first sync after a rebuild announces nothing, so an additive column loses nothing a bump would keep. A column on a table the rebuild carries belongs in the salvage as well.
- A test of the notification through a real daemon counts the `[arrivals] <account>: N new message(s)` info lines under `<data_dir>/logs/`, since neither `mp sync` nor `sync.completed` lists the mail a pass announced (PERSO-306).

## A glibc release binary takes its build runner's glibc as its floor (2026-12-01, PERSO-198)

- GitHub moved `ubuntu-latest` to Ubuntu 26.04 (glibc 2.43) between 2026-10-19 and 2026-11-19, above Debian 13's 2.41, so the `x86_64-unknown-linux-gnu` leg of `release.yml` is pinned to `ubuntu-24.04` (glibc 2.39), the image v0.12.0 was built on. A floating runner label changes what a glibc archive runs on without any commit in this repository.
- The musl leg needs no pin: `cross` builds it inside its own image and the binary links no libc of the runner. The `.deb` step needs none either: cargo-deb writes the archive itself and compresses with xz, so the runner's `dpkg-deb` defaults do not reach the package.
- Neither the musl leg nor the `.deb` step has run on the 26.04 image, whose Docker 29 uses the containerd image store; a prerelease tag is the first run that shows it.

## Threading Gmail rows by X-GM-THRID: what the build and its review rounds found (2026-12-01, PERSO-211)

- `async-imap` 0.11.2 has `gmail_labels()` and `gmail_msg_id()` on `Fetch`, no accessor for the thread id, and keeps the parsed response private. `imap-proto` 0.16.6 parses `X-GM-THRID <number>` into `AttributeValue::GmailThrId(u64)`, in Gmail's own attribute order and at `u64::MAX`, so the id is read where the repository reads its own FETCH answers (`FetchResponse::gmail_thread` in `src/imap_client/checked.rs`) and no crate was added or bumped.
- A Gmail fetch item goes only to a server that offered `X-GM-EXT-1`, since a server may refuse the whole command for an item it does not know. `a_server_that_is_not_gmail_is_sent_the_commands_it_always_was` (`src/imap_client/thread_id_tests.rs`) pins the commands a plain server receives byte for byte.
- Capabilities are read only on a pooled connection, after LOGIN. A session opened outside the pool sends no `CAPABILITY`, so the pool records the last answer per server and user (`pool::offers_gmail`) and such a session takes the record, which is false until a pooled connection has reported. A `message.fetch` in that gap stores `NULL` and the re-thread of the next pass over its mailbox gives the row its id. The server search cannot wait for the record and goes by the host name until then (`imap_client::is_gmail`).
- A server may put a `FETCH` nobody asked for into any answer (RFC 3501 7.4.2), and Gmail puts flag changes into the answer to `UID FETCH <uids> (X-GM-THRID)`, for UIDs inside the request and outside it. A reader that maps every `FETCH` with a UID to a value lets a flag update replace the real answer with nothing: the re-thread stored the empty string on a row whose thread Gmail had named, for good. Take only a `FETCH` that carries what was asked: `(msg.uid?, msg.gmail_thread?)` in `fetch_thread_ids_on_session`, the bytes in `fetch_resolved_copy`.
- Empty bytes parse as a message (`parse_mail(b"")` succeeds), so a flag update read as the message fails later and under another name: the restore of a refused delete reported the copy gone because it found no Message-ID.
- `NULL` in `messages.conversation_id` means nobody asked the server, and the re-thread's candidates are exactly those rows, so a writer that fills the column without threading the row takes the row out of the repair. An ingest that updates a row keeps the row's thread; when it was handed raw bytes it therefore leaves `NULL` standing and turns a settled `''` back into `NULL` when it brings an id that is not empty.
- The second half exists because a windowed pass over a renumbered mailbox leaves old rows on UIDs the new numbering never gave their message: the engine unbinds only the UIDs it listed, the re-thread asks by the stale UID, gets no answer and settles the row with `''`. This cannot loop: the re-thread never writes `NULL`, only a download that brings an id does, and each further question costs one download of the row's message first.
- That rule is on what the ingest was handed (`input.raw`), not on the stored row. A Graph account's row can hold raw bytes (the outbox's Sent copy), but no Graph ingest is handed both bytes and a `conversationId`; `an_update_handed_no_raw_bytes_writes_the_conversation_it_brings` pins the Graph half.
- A repair that asks the server by UID keys its answers by row id, never by Message-ID: two rows of one Message-ID in one mailbox are a supported store state (`ingest_twin`), each can sit in a Gmail thread of its own, and keyed by Message-ID both took the id answered last (`ingest::rethread_rows_by_id`).
- Gmail lists one message in several folders and each listing is a row with the same thread id. `thread_from_conversation` picks the oldest row that has a thread, so listings whose headers name nothing stored, or a parent of their own Gmail thread, meet in one thread whichever folder syncs first. A message whose headers name a parent in another Gmail thread does not: a listing stored before the parent follows the id and one stored after it follows the headers.
- Every guard of a repair needs a test that fails without it. A reviewer removed five guards of the re-thread together (the 1,000-UID commands, the stopped pass, the connection's own capability, the UIDVALIDITY comparison, the settle of a UID the server dropped) and all twelve tests of the first round still passed. A later review found three more by mutation, each with every test green: a refused re-thread command passed over instead of ending the re-thread (the rows it named were settled with `''` for good), the candidates not held to the UIDs a server issues (a row parked on its `-id` sentinel failed the reading of the candidates and its mailbox was never re-threaded), and a failed `CAPABILITY` writing `false` over the pool's Gmail record. When the code is already right, the test is proven by applying the mutation, watching it fail and reverting.
- The session pool hands out the session returned last and keys its sessions by host, port and user, which decides the connection a test's command arrives on.

## The desktop app aborted when WebKit stopped a reader request mid-answer (2026-12-01, PERSO-367)

- The `mpmsg` scheme answers from a tokio blocking thread. wry 0.57 checks the request is live, then calls `didReceiveResponse`, `didReceiveData` and `didFinish` on that thread, while WebKit delivers `stopURLSchemeTask:` (a frame removed or reloaded, here the reader re-rendering a draft after an editor save) on the main thread. Nothing orders the two, so a stop between the check and the call makes WebKit throw an Objective-C exception (tauri-apps/wry#1822; the upstream fix, wry PR #1856, is not in a release as of 0.57.3).
- wry wraps each call in `objc2::exception::catch`, which cannot catch under `panic = "abort"`: the exception reaches a frame that cannot unwind, `panic_cannot_unwind` runs and the process aborts. Tauri's size guideline recommends `panic = "abort"`; the desktop release profile now leaves it out, which also covers Tauri's own `ipc:` answers, sent from worker threads the same way.
- Unwinding costs size: the release `mp-desktop` grew from 14,179,744 to 19,666,016 bytes (+38.7%) on the same commit, in `__text` (+1.9 MB), `__eh_frame` (+1.1 MB) and `__gcc_except_tab` (+0.8 MB).
- The `mpmsg` handler hands its finished answer to `run_on_main_thread`, so the check and the calls run on the thread that delivers stops and a stop lands before or after them, never between. The e2e spec `06-reader-stops` removes 400 reader frames 0 to 6 ms into their load: answered off the main thread, a build with `CARGO_PROFILE_DEV_PANIC=abort` aborted in four runs out of four, by round 300; answered on the main thread, 2,000 rounds passed.
- The macOS crash report of the stripped release build had bare addresses. Rebuilding the installed commit without stripping did not give the same layout (LTO ordered functions differently), so the frames were matched by instructions, with branch and `adrp` immediates masked, between the installed binary's `LC_FUNCTION_STARTS` and the rebuild's. `logging::init` now installs a panic hook that writes the thread, place and message to `mp-desktop.log`, then calls the default hook; the file writer is unbuffered, so the line is on disk even before an abort.

## Tailwind 4's `outline-none` silences a later `focus-visible:outline-2` (2026-12-02)

- In Tailwind 4, `outline-2` sets `outline-style: var(--tw-outline-style)` with the width, and `outline-none` (or `outline-hidden`) sets `--tw-outline-style: none`; on one element the variable wins, so `outline-none focus-visible:outline-2 focus-visible:outline-ring` computes to `outline-style: none` with a 2px width and the ring colour, and draws nothing. In Tailwind 3 the width utility carried no style and the same classes drew a ring.
- Twelve desktop rows and controls (the mail, search, contact and agenda rows, the calendar's blocks and calendars panel, the row toggles, the reader body) showed no keyboard focus ring for this reason; they now add `focus-visible:outline-solid`. A guard in `src/app/colour-guard.test.ts` parses each source file and fails on any class string (a string or template literal over any number of lines, or the string arguments of one `cn(...)` call) that holds the class `outline-none` or `outline-hidden` and a `focus-visible:outline-<n>` width but not the class `focus-visible:outline-solid`.

## Syncing notes through a mail folder: what five review rounds found (2026-12-02, PERSO-373)

- An absence in a shared folder proves nothing: a lost APPEND answer, a hand deletion in Outlook, a server reset or an item flagged `\Deleted` all look like the other machine's clear. Only an explicit tombstone may clear a note, and tombstones never expire, since any expiry lets a machine that was away longer bring the note back. A note missing from the folder is appended again from the local copy.
- Wall-clock seconds cannot order versions: two writes in one second compared by content hash undid an edit, and a bare write counter let two offline edits beat one later edit. A hybrid logical clock in milliseconds (`ms = max(now, highest seen)`, a counter for equal `ms`) orders concurrent edits by time and an edit made after seeing a version above it, whatever the clocks say.
- A pooled IMAP session checked out after a failed command may have another mailbox selected: the cleanup's `UID STORE`/`EXPUNGE` ran in INBOX and deleted a real message. SELECT the notes folder again before any write, and end the pass at the first refused read.
- Never delete a server copy of a note unless the copy kept for it was read and parsed in this pass or just appended; a stamp in a Message-ID says nothing about whether the body is readable. A corrupt keeper is replaced by appending the local version before anything older goes. A single copy with nothing older is not read, so a corrupt one is not repaired until a second copy appears.
- Graph creates a MIME message only in Drafts, so a note is created there and moved. A move can commit and still return an error, and a user can edit the item in the gap: reuse or delete an item left in Drafts only while Drafts lists the exact `(id, changeKey)` recorded at creation, and delete with `If-Match`.
- Proton Bridge drops `X-` headers at APPEND, so the merge stamp travels in the Message-ID. On an Exchange account read over IMAP the folder is reached over EWS alone, since Exchange's IMAP cannot see a folder once it is hidden ("Exchange's IMAP cannot reach a folder hidden through `PR_ATTR_HIDDEN`"). A Graph listing follows `@odata.nextLink` with no page cap, since tombstones that never expire pass 5,000 messages in about a year.

## The login gate's holds on disk: what the review rounds found (2026-12-01, PERSO-309)

- A hash of a secret kept on disk must be keyed by something as hard to get as the secret itself. A key derived from the machine ID and the uid makes the file the first password-derived data on disk for the keyring backend. `login_gate` keeps 32 random bytes in the active secrets backend (`login-gate-key`) and creates them with the first row, so a daemon with no refusal writes no secret.
- A key held in memory and stored once goes stale when the backend is emptied under the running process. `config.reset_secrets` removes `secrets.enc` while the daemon goes on writing rows under the key, so the next daemon cannot read them. Whatever empties the backend must tell the holder (`login_gate::secrets_reset`), which stores the key again before the next row.
- A cleanup that must follow a destructive call runs whether or not that call succeeded. `config.reset_secrets` removes `secrets.enc` first and can fail afterwards on a token cache, and `?` on its result skipped both the re-arm of the login gate's key and the reopen of the backend.
- The parameters of a call are checked before anything the call does, the steps a caller wraps around it included. A reset refused with `-32602` had removed nothing, yet the wrapper told the gate of a reset and opened a backend.
- No path may open the secrets backend from the default configuration. The backend is a first-kind-wins singleton, and a daemon with no configuration, or one that does not load, holds `GlobalConfig::default()`, so `secrets::init(snapshot.config.secrets_backend)` there opens the encrypted file and the daemon refuses `secrets_backend = "keyring"` until a restart. `config.reset_secrets` did this on `main` when it went through, and this branch's first error path did it again. Every open on the daemon's own initiative goes through `open_secrets_backend`, which opens only for a configuration that loaded. A snapshot whose state is not `ok` always carries the default configuration and no account, so a method that needs an account never gets that far; `account.credentials` with no `account` parameter does, and still opens the default backend on such a daemon (seen 2026-12-01, not fixed on this branch).
- A key fixed lazily by the first caller (a `OnceLock` behind `fingerprint`) must not decide for good whether state can be persisted. A Graph account asks the gate at its first tick, before a secrets backend that failed to open, so the process key was marked as unkeepable and the later reset could not keep the list. The origin of such a key is "made early", and the backend is asked about it each time the list is to be kept.
- A branch that only a hand-built state reaches is deleted, not pinned by a test. `keep_at` merged a row of the file into a row the list had recorded before it was kept, and a unit test built that state; in a daemon the rows recorded early are hashed under a key made before any backend could be asked, which no file the list can read was written under, so the branch and its test went.
- A state file two daemons may share is saved row by row, and only a new fact from the server may write a whole row. A row touched for any other reason (its login set changed, the user ended the hold, a load-time correction) amends a row the file still has; otherwise a daemon restores a row the other one ended on an accepted login.
- A correction applied at load (a hold cut after a clock set-back) must be written back at that load, or every later start repeats it; a profile daemon never reaches the dial that would rewrite it.
- Once a save names only the rows it changed, a file found unreadable mid-run needs an explicit "replace with the whole list" path, or the save replaces it with a partial list.
- A persisted hold needs its true end time even once ended; writing "now" lets a later clock set-back start it again.
- A blocking `flock` under the gate's mutex would let one stopped process stall every login, hence the 500 ms bounded wait and the 30 s save retry.
- A secrets read on the daemon's start path runs on a blocking thread and is still awaited before the socket is bound, since the dials that follow hash under the key; a keyring that prompts therefore delays the start.
- A log line that counts a collection goes stale when the collection gains another source. "took up N refused login(s) from <file>" counted every row of the list, and said 1 over a file that did not exist once a list could hold rows before it was kept.
- An order between a fast step and a slow one is tested by making the fast step slow. Reading `login-holds.json` takes far less than a connect and a login, so a daemon that read it only after its account runtimes were up still sent no refused password, and every restart test passed with the call moved. `MAILYPOPPINS_DAEMON_FAKE_GATE_DELAY_MS` delays the read, and `a_restarted_daemon_reads_its_kept_refusals_before_its_first_login` fails for a start in the wrong order.
- State kept across a reset keeps what it exposes. After `config.reset_secrets` with the encrypted file the passwords are gone, while the kept rows and their key in the new `secrets.enc` still let someone who reads both files and knows the machine ID and the uid test guesses of a refused password, until the row is dropped. It is accepted and written down (`docs/secrets.md`, the decision log), not found later.

## A test that hands work to `spawn_blocking` leaves its sandbox: the path overrides are thread-local (2026-12-01, PERSO-309)

`config::test_env` overrides the home, the config directory and the data directory per thread, so that tests run in parallel without `std::env::set_var`.
Code a test reaches on another thread sees none of them: `tokio::task::spawn_blocking`, `std::thread::spawn` and a multi-thread runtime's workers resolve `config_dir()` and `mailypoppins_data_dir()` to the user's own directories.
On this branch that wrote the user's files: an in-process test that swaps a configuration goes through `reconcile` to `open_secrets_backend` and `login_gate_task`, both on blocking threads, so the process-wide secrets backend was opened at the real `~/.config/mailypoppins/secrets.enc`, the list of the login gate (one per process, filled by every test that records a refusal) was kept at the real `<data_dir>/login-holds.json`, and the next save put `login-gate-key` into the real secrets file and the tests' rows into the real holds file.
The suite stayed green throughout; only a listing of the home directory showed it.

- Process-wide state that a test can reach off its thread must not persist in a unit test. `login_gate::keep` and `secrets_reset` do nothing under `cfg!(test)`; the tests of the kept list build their own `Refusals` over a tempdir and a fake backend, and the daemon tests run the built binary with `MAILYPOPPINS_DATA_DIR` and `MAILYPOPPINS_CONFIG_DIR` in its environment, which every thread sees (`the_list_of_a_test_process_is_never_kept`).
- Resolving the paths on the caller's thread and passing them in is not enough when the singleton behind them is opened off-thread as well: the secrets backend is one per process and was opened by `spawn_blocking` at the real path.
- The check is a sandbox home, not a green suite: `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME` pointed at an empty directory (with `CARGO_HOME` and `RUSTUP_HOME` kept), `cargo test --workspace`, then `fd . <sandbox> --type f --hidden | rg mailypoppins` must print nothing. An agent that adds a file under the config or data directory runs it before the merge.
- `main` has the read half of this already (measured with `strace -f -e trace=openat` over the lib tests of `4919bab0` under a sandbox home): the tests open the home's `secrets.enc` once, read-only (by the code through `open_secrets_backend`, which makes the user's real secrets the backend of the test process), open `<data_dir>/logs/mailypoppins-<date>.log` for appending, which failed only because the sandbox has no `logs` directory, and look for `blocked-senders-owed.json`, `tokens/renewed-graph.enc` and `signatures/` there. The secrets file came out of that run byte for byte as it went in.
- The thread-local overrides now have a floor (2026-12-10, PERSO-369): with the `test-support` feature, which only `[dev-dependencies]` turn on, a thread that has no override resolves into `<tmp>/mailypoppins-tests/<pid>/sandbox-home`. Test builds of the `mp` binary carry the feature as well, since Cargo unifies features across a test build, so every program's `main` and every example calls `config::use_real_directories()` first; an entry point that forgets it reads a sandbox when built for tests, which `tests/cli_profile.rs` catches for `mp`. The strace count of opens under a sentinel home went from 49 to 1, the TUI directory picker listing `~/Downloads`.

## The TUI's hint bar reads what the dispatcher reads (2026-12-02, PERSO-361)

- A hint bar that gathers its keys by rules of its own drifts from the keys that run. The bar listed `gm`, `gl`, `gr` and `gf` under `g` in Contacts and Calendar, where they run nothing, and an empty hint for the second `g` of `gg`. The bar, the which-key popup and the dispatcher now read one source each: `App::pending_continuations` for a pending leader and `App::text_input` for the input that holds the keyboard.
- An input that takes every key as text has no hints at all, not just no view keys: `j`, `Enter` and `a` are characters there as much as Space. The jump-to-date, attach-file and note prompts showed the pane's hints because each was checked by a condition of its own in `handle_key`; `text_input` names them in one place, in the order the keys were always routed.
- A footer hint that names destinations costs the hints of each one it names. `Space c/a Contacts/Calendar` took three hints at 120 columns; `Space Views` takes one, and the leader's own list names the views once Space is pressed.

## Exchange renames its own Archive folder only through a language change (2026-12-02, PERSO-292)

- When a folder named `Archive` exists as Exchange creates its default archive folder, the default one is named `Archive1` (a known issue, Microsoft KB 4010182). IMAP `RENAME "Archive1" "Archive"` answers `BAD Command Argument Error. 11` and EWS `UpdateFolder` of `folder:DisplayName` on `DistinguishedFolderId archive` answers `ErrorFolderSavePropertyError`, even with no other `Archive` left.
- What renames it: with the other `Archive` emptied and deleted, Outlook on the web's Region and time zone settings saved in another language and back, each time with "Rename default folders so their names match the specified language" ticked. On TUM on 2026-12-04 that turned `Archive1` into `Archive` with its UIDVALIDITY (120) and every mail kept, so mp, after `server = "Archive"` in the config, synced on with nothing downloaded again.
- Apple Mail on an Exchange ActiveSync account finds the archive by the name `Archive` and creates the folder when missing (iOS offers no Archive Mailbox setting for an Exchange account), which is how the duplicate arises; with the default folder named `Archive`, Apple Mail, Outlook and mp share one folder.
## Exchange's IMAP cannot reach a folder hidden through `PR_ATTR_HIDDEN` (2026-12-04, PERSO-373)

- On TUM's Exchange a folder hidden through EWS (`PR_ATTR_HIDDEN` true) is left out of IMAP `LIST`, `SELECT` answers that it does not exist, and `CREATE` of the same name answers `NO Folder name is reserved`. Nothing over IMAP reaches it again, so the first notes pass created and hid `Mailypoppins Notes` and every later pass failed with that error, on every machine.
- EWS reads and writes the hidden folder as usual: `FindFolder` with a `DisplayName` restriction under `msgfolderroot` finds it, `CreateFolder` with the property inline creates it hidden in one call, and `CreateItem` (MIME, `SaveOnly`), `FindItem`, `GetItem` with MIME content and `DeleteItem` keep the Message-ID and a base64 body byte for byte; an 8-bit body comes back as quoted-printable, which the parser decodes. On an account with an `[accounts.ews]` table the notes folder is therefore reached over EWS alone (`notes_sync/ews.rs`), never through IMAP; a visible folder an older build left is hidden and kept.
- The first build counted on its `SELECT` after a refused `CREATE` to reach the hidden folder, and a fake IMAP server that dropped the folder from `LIST` but still answered `SELECT` passed the test; that server does not exist, and the fallback was never run against Exchange. A fake of a server's quirk is written from a live trace of that quirk. The fallback stays for plain IMAP, where the other machine may create the folder between this one's `LIST` and `CREATE`.

## A soft break is the trap behind every run-on signature (2026-12-04, PERSO-391)

- pulldown-cmark renders a CommonMark soft break (a newline without two trailing spaces or a backslash) as a newline in the HTML source, which every client shows as a space. Dotfiles commit 547b768 moved the signature's hard breaks from `\` to two trailing spaces to keep backslashes out of the plain part, and Neovim trims trailing whitespace on save, so every draft edited afterwards sent its signature as one line while the plain part looked right.
- `markdown_to_html` now maps `Event::SoftBreak` to `Event::HardBreak`, so a typed newline is a `<br />` wherever the HTML is built (the send, the server copy, `draft.html`). A code block is untouched: pulldown-cmark hands its newlines over as text, not breaks. The trailing spaces `html_to_markdown` and the forward header write are still hard breaks and stay one `<br />` each.
- The blockquote's `white-space: pre-wrap` had to go with it: it was there to keep the line structure of quoted text, and beside a `<br />` it renders the newline pulldown-cmark writes after each one as a second break. A test that looks for `<br />` in the HTML source does not catch that; the style decides what a reader sees.

## A dead IMAP connection held an account's turn for hours (2026-12-08, PERSO-394)

- After login no IMAP command had a deadline, so on 2026-12-07 a drafts reconcile whose connection died with the network waited for ever inside the account's turn, every later tick joined it, and only a daemon restart freed tum. A deadline per command would cut a large FETCH that is still downloading; the daemon instead watches for silence, two minutes without a byte from the server, and the IDLE wait is exempt from it, with its own absolute bound.
- A silence watch above TLS sees no progress while a single record trickles in, since the TLS layer hands over nothing until the record is whole: count the raw TCP bytes beneath it.
- async-imap's IDLE timeout restarts on every line, so a server that says `* OK Still here` every 20 seconds kept an IDLE round open for ever: bound the whole wait.
- Recognising a timeout by its words matches a server's `NO` that happens to use the same words: keep the error typed up to where it is classified.
- async-imap writes one command in several pieces, so the step a silence names is read only from a complete line.
- With a tokio runtime the silence timer is tokio's, which a paused clock drives in tests; without one it is async-std's.
- The fake IMAP server's `read_line` lost a split `DONE` when another `select!` branch won, so partial lines are kept in a persistent buffer (`read_until`).
- The daemon's first sync of an account runs before its runtime starts and exits 0 even when mailboxes fail, so a test of tick behaviour goes through `sync.quick`; the turn watchdog does not see that first pass.
- Under `start_paused`, `Instant::now()` can repeat across a drop and a re-take of the turn, so the turn watchdog task is aborted on release rather than identified by its timestamp.

## A key replayed into a lazily loaded dialog does nothing by itself (2026-12-09)

- While a dialog's chunk loads, `holdKeys` in `clients/desktop/src/components/shell/keyHold.ts` catches the keys on the window and replays them once the dialog is drawn. A dispatched `KeyboardEvent` is untrusted, so the browser runs no default action for it: no character is typed, Backspace deletes nothing, Enter submits no form and Tab moves no focus. The replay reproduces each default itself, and it stops at a key whose default it cannot reproduce (Ctrl+Backspace, Shift+arrows) rather than replaying later keys against the wrong text. jsdom runs no default either, which makes it a faithful test bed for this.
- `String.prototype.lastIndexOf` reads a negative start as 0, so the line start before a caret at 0 is found at index 1 when the text begins with a newline: guard the caret at 0 before searching from `start - 1`.
- Vite moves the modules that the entry and the lazy chunks share into chunks of their own (the store, the dialog primitives, the button), and `index.html` loads them with `modulepreload` before the first paint. A budget on the entry chunk alone misses that weight, so `scripts/check-bundle.ts` also sums every chunk that `index.html` names.
- The browser preview's mode refuses `vite build`, and `fixtureGuard` refuses any `src/fixture` module in a build, both to keep the fixture backend out of a shipped bundle. To check the lazy chunks in a production bundle, call Vite's `build()` with `configFile: false`, the preview's `@/lib/tauri` alias and an `outDir` outside the repo, from `clients/desktop`, and serve the output with a static server.

## The editor's exit can beat the watcher's report of the same save (2026-12-10, PERSO-382)

- When `:wq` breaks a draft's frontmatter, the embedded editor's exit can reach the reducer before the drafts watcher's `draft.changed`; the cached row still holds the old id, and a preview mounted on it asks the daemon for a draft it dropped (-32602). Find the row by its path after a fresh Drafts read, never by its old id or stem: a stem fallback picks an unrelated draft whose id happens to equal the old stem.
- A list answer is stale only relative to what the follow waits for: a Drafts read sent before the save can still land after the exit and consume a pending follow, so the follow stores the list generation it waits for.
- The browser-preview fixture must order skipped drafts as `store::drafts::scan` does (by path), or ordering tests pass against an order the daemon never produces.

## A notification floor and a thread merge both reach further than the bug (2026-12-10, PERSO-368, PERSO-363)

- Leaving Sent out of Graph's "newer than held" floor fixed the rebuilt store but silenced an account that holds nothing but Sent mail; gate the exclusion on whether the account has synced (a `sync_cursors` row) rather than on which mailbox a row is in. The `sync_window` test helper writes no `sync_cursors` row; use `sync_folder` with an identity for a synced baseline.
- Moving a whole thread when one copy resolves its parent drags along every unrelated message the server grouped with it, and a reused Message-ID merges two conversations; move only the message's own copies and the replies whose `In-Reply-To` names it, walking down the chain.
- Folder order matters twice: the reply can arrive before its parent in the same batch, so the parent's arrival gathers the stored replies that name it.

## Timings on a shared host need a calibration, and a probe must wait for the effect it measures (2026-12-10)

- Raw timings of unchanged desktop code moved by up to a factor of 2 between `pnpm perf` runs at load averages of 17 to 80. The harness runs a fixed workload beside every page load, and `pnpm perf:compare` scores a timing by its change relative to that workload. Counts, bytes, renders and DOM nodes need no correction and were identical across runs.
- A probe that waits for quiet after an event scores a deferred or dropped effect as 0 ms. The change-event probe flips a row's `seen` flag in the fixture and ends at the frame where the row and the sidebar's unread count show it; a timeout fails the run.
- Playwright's headless Chromium needs `--no-sandbox` on the home server, and `perf_event_paranoid=4` there blocks instruction counters, so CPU time comes from CDP `Performance.getMetrics`.
- Under heavy load, UI tests in `clients/desktop` time out at the default 20 s; `pnpm vitest run --testTimeout=120000` separates a load timeout from a real failure.

## Promoting a conflict copy without losing a save made during the promotion (2026-12-10, PERSO-395)

- A check-then-unlink loses whatever an editor saves between the last check and the unlink, however often the check is repeated. `promote()` takes the copy aside with a rename to `.<name>.mp-promoting` first, hashes the file it now holds alone, and puts it back with a hard link when the hash moved; an editor's save after the rename lands in a new file at the old name, which the next scan folds into a conflict copy of the promoted draft.
- A test of a race window needs its hook inside the window. The first test saved through a hook that fired before the rename, where the old code's first check already caught the save, so it passed on the old logic too; only a second seam after the take, ported into the old code for one run (`the save is lost: ["Local text"]`), showed the window closed.
- A file a crash leaves taken aside is the user's text: the reconcile's start puts it back when the name is free, keeps it as a conflict copy when another file holds the name, and drops it only when that file has the same bytes.
- Lineage that has to survive a store rebuild lives in the draft's frontmatter (`replaces:`), not in the store; it travels in the carrier on IMAP and Graph and is never written into the sent message.

## A test that shares process-wide state needs its own key, and a silence test must start after the bootstrap (2026-12-10, PERSO-402, PERSO-405, PERSO-406, PERSO-403)

- The TUI's uid index is process-wide and keyed by account and mailbox: a remove-delta test that lists a shared account can have its uid table replaced by another test's listing mid-test. Give such a test an account of its own.
- The drafts watcher announces the drafts already on disk a poll and a debounce after it starts; a test asserting silence waits for that announcement first, or it catches the bootstrap and flakes.
- Concurrent saves in the login gate wait for the lock instead of racing the file; a save kept waiting gives up until the retry rather than dropping a row.
- A border hint and the key dispatcher must read the same source (`app.text_input()`), or an overlay over an armed prompt shows keys that do nothing; a golden frame with the overlay open catches the divergence.

## A local-only filing needs a row that outlives a store rebuild (2026-12-10, PERSO-389)

- A copy filed locally under a synthetic UID survives a store rebuild only if an outbox row carries it: `refile_discarded` refiles outbox rows and nothing else. Give every local-only filing a row; a row with no server target is a record row (`OutboxRow::is_record`) that no drain ends, no count includes and no discard removes.
- "The server files its own Sent copy" holds only for mail the server submitted. A message mp files without sending (an iMIP cancel to nobody) has no server copy, so on Gmail and Proton mp appends it to Sent itself; `save_to_sent = "never"` keeps it local under a record row.

## A windowed list loses a reveal to a no-op scroll update and to an unmeasured box (2026-12-10)

- The desktop list (`clients/desktop/src/components/list/useWindow.ts`) computes the scroll position that shows the cursor row during the render that moves the cursor, so the row is mounted before the shell's focus effect looks for it. A browser answers `G`'s own scroll with a scroll event at the position the window already holds; when the handler still set state (a new object with the same numbers), React had an update queued, re-ran the next key's render with it and dropped the reveal that render had set, so `gg` right after `G` left the box at the bottom. The scroll handler sets state only when the first visible row or the box height really changes.
- Unzooming the reader mounts the list anew, and its first render has no measured box height: the reveal used the 800 px fallback, and the first measure then replaced the pending position with the box's 0, so in a shorter box the cursor row ended below the fold. The hook marks a view as measured and reveals once more after the first measure, keeping a pending reveal instead of the box's position. `window.test.tsx` pins both with a scroll event fired after `G` and a `clientHeight` stubbed to 600.

## One setting, one reader: clients take a policy from the answer, not from the file (2026-12-10, PERSO-386, PERSO-407, PERSO-366, PERSO-358)

- Two readers of one setting drift: the desktop read `config.toml` while `tb` followed the daemon's loaded configuration. A rendition answer now names the `remote_images` policy it was written under, and every client serves under that value, strict when an older daemon sends none or the daemon does not answer.
- A test that pins the bug an issue reports is replaced in the fix commit, with a doc comment naming the issue; holding the fix back to keep the test green kept the bug.
- A browser reads a charset declaration only in the first 1024 bytes, in any attribute order, and also inside `<script>`, `<style>` and `<title>` text but not inside a comment; scan with the same attribute walker the browser's prescan follows, not a regex that assumes `http-equiv` comes first.
- A client-supplied string written into a log line is escaped, or a client can forge a second record with a newline.

## A pooled IMAP session dropped mid-command, and a health check that waits on a store (2026-12-10, PERSO-364, PERSO-390, PERSO-396)

- A future dropped from a `buffered` stream (a pass that stops at the first silence) leaves its pooled session in the middle of a command; returned to the pool, the next borrower reads the old command's tail. `PooledSession::command` marks a session busy until its command completes, and a session dropped while busy never goes back to the pool.
- The account's health check reads the store only for an account whose runtime is Ready: a store still opening holds its lock, and the health report and bootstrap would wait on it.
- A server pushes FETCH responses nobody asked for (flag updates). A reader that takes the first FETCH as its answer must check it carries what was asked (the headers, the body bytes), or a flag update becomes a search hit or an empty draft copy.

## A test sandbox leaks through every home lookup it does not own (2026-12-10, PERSO-410, PERSO-411)

- Resolve `~` and the home folder through `config::home_dir()` and `config::expand_tilde`, never `dirs::home_dir` or `shellexpand::tilde`: those read the real `$HOME` and escape the test sandbox. The only exception is the parity oracle's build cache, which must outlive a run.
- A sandbox keyed by pid alone inherits a dead run's files when the pid comes back; key it by pid and start time, and prune other runs only after a day without a change.
- A test that depends on today reads the clock through the app's seam (`app::calendar_now()` pinned with `test_clock::PinnedNow`), pinned just before midnight, or it fails once a day.

## A CSP meta tag read as a browser reads it (2026-12-10, PERSO-412)

- Strip CSP metas with the same memoized tag walk as refresh tags; a regex that expects http-equiv first and quoted lets a sender's policy through.
- A fixture that pinned the old output is regenerated, and each changed row says why, so a security fix never reads as a weakened check.

## Every pooled IMAP command behind one guard (2026-12-10, PERSO-415)

- Making `PooledSession::command` the only production path to a pooled session turns a forgotten guard into a compile error; `session()` exists only in test builds and `stream()` reads capabilities without issuing a command.
- A borrower that holds a session across calls must redo its own state (the selected folder) on the fresh session that replaces a dropped one.

## Resolving a drafts-mirror conflict by hand (2026-12-10, PERSO-395)

- Every refusal of a resolve returns before any file is retired or renamed, so a refused resolve never leaves a half-settled pair; the crash window between retiring the original and promoting the copy is covered by the orphaned-copy promotion of the next scan.
- A conflict copy carries its original's status and can be sent, so every guard the original gets (mid-send, unparseable file) must also be asked of the copy.
- Report what was dropped only once a file was really retired; an answer naming a draft that is still on disk misleads the user into deleting it again.

## Benchmarking the daemon on a shared machine (2026-12-10)

- SQLite plans two of ingest's lookups by `message_id` on index prefixes that stop before it: `(account, mailbox)` of the unique key for the rebind lookup and `account` of `messages_in_reply_to` for the thread lookup, although `messages_message_id` exists; every insert then scans the mailbox or the account (`EXPLAIN QUERY PLAN` shows it): `mkfixture` writes 5 000 rows in a few minutes but 50 000 in 83 minutes, and a writer inserts 88 rows/s into the 5k store against 9 into the 50k one.
- Under the load of the other agents on the home server, two separate runs of `scripts/bench/run.sh` on the same commit drift by up to 77% on the machine calibration and by more than 10% on 124 of 130 times; a time is compared with `run.sh --ab`, which runs the old and the new build side by side and scores the ratio within each pair, and only counts (bytes, rows, requests) are compared across runs.
- A latency probe that stops at the frame that moves the cursor scores a deferred preview as a win, because the move gets cheaper while the content the user waits for arrives later; a probe ends at the frame that shows that content.

## A reused reader frame swaps its document by replace, and a no-op state update can still commit (2026-12-10)

- Setting `src` again on a reused iframe pushes a session history entry per message, and Back then shows an earlier message's body under the selected one's headers. The desktop reader (`clients/desktop/src/components/reader/frameNav.ts`) loads each later document with `contentWindow.location.replace`, so the history length stays constant.
- A `setState` updater that returns the current value is dropped eagerly only when the fiber has no pending work; on a component that a context change has just rendered, React still renders it and commits an empty pass. The terminal and agent hosts measured their slot that way after every store commit, which cost one extra commit per move; `use-slot-rect.ts` compares against a ref of the last rectangle and calls `setState` only on a change.
- A probe that waits only for the invokes in flight does not wait for work deferred to idle time: a read ahead owed by the last move can land inside the next measured window, which looks like an extra read but is the same read, delayed.

## Selector subscriptions break whatever relied on rendering on every change (2026-12-10)

- The desktop app state moved from one context to an external store read with `useAppSelector` (`clients/desktop/src/app/store.tsx`), and a cursor move went from about 1,250 renders to the pane and the two rows it involves. A selector that builds an object or array returns a new one on every call, so `useSyncExternalStore` sees a change on every store update and renders as often as the old context did; such a selector needs `shallowEqual` or `deepEqual`. A Set, a Map or a Date has no own keys, and a key-by-key `shallowEqual` called any two of them equal until it compared them by identity.
- The editor and agent hosts measured their slot on every render, which used to be every state change; once they rendered only on their slice, a slot that moved with the layout left the overlay behind. `<Remeasure>` subscribes to the whole store only while a pane shows and remeasures after each commit.
- A closed dialog now unmounts, so an effect that lived in an always-mounted dialog stopped running: the sign-in's `operation_cancel` moved to `SignInCancel` in the shell, and the intercepted-links dialog keeps the answer of a fetch it started before a remount, because `intercepted_urls` drains the daemon's log and a dropped answer loses the entries. `wizard.test.tsx` and `reader.test.tsx` caught both.
- A `setState` during render reruns the component before commit, so a counter of committed renders misses the second pass; `useWindow` now records its reveal in a ref written in a layout effect.
- `useSyncExternalStore` renders each store notification at once, where React gathered the context updates of several daemon answers into one render: startup went from 4 commits to 6. The store now notifies a change made outside a browser event in one `MessageChannel` task with the others made before it, and `useWidth` measures its element in the callback ref, since the shell's render for a ResizeObserver's first report was not gathered with the store's. With both, startup commits 4 times again.

## Daemon test flakes: silent body fetch and the notes counts event (2026-12-10, PERSO-416, PERSO-417)

- A failed sync turn still runs the drafts and notes mirrors on a fresh pooled session, so a test cannot use "the next tick logged in" as proof that a silent session was dropped; assert that every silent connection was hung up, that no byte reached it after the silence, and that no tick failed between the silence lifting and the ingest.
- `Watch::before` refuses every read, write and flush on a connection marked silent, so a session reused by mistake sends nothing and only costs the mirror one warning; a test that needs to see such a reuse must make it cost a tick.
- The daemon's first counts update arrives about 1.5 s after start and announces the seeded Inbox counts; a no-event window must wait for that announcement first (subscribe before the snapshot, wait for the event, never for a time).

## Drafts and notes folders check UIDVALIDITY after a re-SELECT (2026-12-10, PERSO-418)

- A pooled folder that re-SELECTs on a fresh session must compare UIDVALIDITY with the baseline its callers' UIDs came from, and on a mismatch keep no session, so every later command of that borrow fails too.
- The call that sets the baseline (`select`, `open`) must check out without re-selecting, or one mismatch wedges the folder for good.
- A same-UIDVALIDITY test is a guard, green on the old code by construction; the tests-first rule is met by the refusal tests, and each compare needs both kinds or an inverted compare passes.

## Without statistics, SQLite takes an (account, …) index over the selective one (2026-12-10)

- mp never runs `ANALYZE`, and without `sqlite_stat1` the planner rates an equality on the leading columns of a multi-column index as good as one on `messages_message_id`. The rebind lookup (`account = ? AND mailbox = ? AND message_id = ?`) walked the whole mailbox through `messages_list`, and the copies count of `gather_into_thread` (`account = ? AND message_id = ?`) walked the whole account through `messages_in_reply_to`, once per new message: a first sync was quadratic. A unary `+` on the column the planner must not index (`+account`) keeps the result, the comparison and the collation, and leaves only the selective index; `INDEXED BY` would instead fail every ingest on a store that lacks the index.
- `src/ingest/plan_tests.rs` traces every statement one ingest runs (`sqlite3_trace_v2`) and fails on a plan that scans a growing table or searches `messages` by `account` and `mailbox` alone, so a statement added to the path later is audited without being named. Cost is counted in SQLite VM steps (`sqlite3_progress_handler` with N = 1), which wall time on a loaded host cannot resolve.
- rusqlite's `execute` and `query_row` prepare the statement afresh on every call; only `prepare_cached` goes through the statement cache (16 statements by default).
- `mailparse::parse_mail` builds the whole MIME tree and fails when one part's headers do not parse; top-level headers alone are read with `parse_headers`. Ingest read `In-Reply-To` and `References` through a second `parse_mail` of a message every caller had already parsed, which cost a parse per message and nothing else.

## Send and pool tests flaky under load (2026-12-10, PERSO-414, PERSO-423)

- A process-wide slot or list keyed by account and row, or by host, port and user, is shared by every test in the binary: give each test outbox its own account, and never name a test user after the server's port, since a later test can get the same port and inherit an earlier test's refusal.
- A fake-server hook that counts "any APPEND" is spent by the drafts mirror's APPEND to Drafts; count per folder.
- Step past a backoff from the stamp the pass wrote, never from a fresh clock read.
- A deadline test whose steps before the one under test take CPU time (greeting, TLS handshake) starts its deadline at the step under test through a cfg(test) seam; one test without the seam keeps proving the earlier steps are covered. Raising the deadline only moves the load at which it fails.
- A time bound in a deadline test separates "the deadline fired" from "waited for the server" when the server holds far longer than the bound; tie the failure to the deadline by its error text, not by a tight bound.
- Order a test's checks with a gate it opens and a bounded poll of the state it waits for, never with a sleep between two server delays.

## TUI draft actions on a draft that does not parse (2026-12-10, PERSO-359)

- A test `Queries` must wrap daemon errors in `mp_client::session::Refused` as the real session does, or `refusal()` reads None and the TUI shows the error chain instead of the daemon's words.
- A pane that wraps entries must keep the start of an entry taller than the pane, since the start names what failed; test the pane at 80 and 100 columns, not only at the wide size the other tests draw.
- A draft file that does not parse is addressed by its stem; the daemon's methods refuse it with -32010 and the line that stops it, the code `draft.approve` already used.

## Graph items removed for good still answer (2026-12-10, PERSO-378, PERSO-422)

- Graph `permanentDelete` moves an item to the hidden Purges folder, where its id still answers 200; check the item's `parentFolderId` against the folder it should live in, and read a 403 `ErrorCannotDeleteObject` on delete as already gone.
- Never `unwrap_or_default()` a fetch: empty bytes parse as a valid blank draft, which then overwrites the local file and dooms the older copy that still holds the text. A fetch that answers None skips the copy; the next pass sees it gone.

## Graph silent token refresh test flaky under load (2026-12-10, PERSO-419)

- A wall-clock bound must sit an order of magnitude from both the deadline it checks and the wait it separates: the test's 200 ms deadline, a 20 s bound, an endpoint that answers after 10 minutes.
- Await the operation under a timeout of the bound itself, so a regression that waits for the endpoint fails at the bound instead of hanging the run.
- The test pins the deadline `gated_token` is given, not `LOGIN_DEADLINE`; nothing pins that constant's value.

## Sync slice cancel and soak readiness tests flaky under load (2026-12-10, PERSO-420, PERSO-421)

- An `operation.cancel` reply means the joiner's token is shut, not that the pass riding another client's tick has asked it to stop; a test waits for the daemon's "stopping that tick" log line before releasing the tick, and the flag is stored before that line is written so the line witnesses it.
- A cancel that lands after the tick passed its stop point is too late, not lost: the cancelled client still reads "cancelled" from the registry, and the tick's "succeeded" describes a pass that did finish.
- The first open of a large store runs the full integrity check; a test that starts the daemon on a big fixture gives readiness its own bound (`DaemonFixture::start_within`) instead of the shared 20 s.

## A component under a memoised parent still renders for a whole-state read, and a lazy chunk can split its shared modules into new files (2026-12-10)

- After the store moved to selectors, a cursor move still rendered the desktop reader twice: once for the move and once for the read ahead, which changes only the reader cache, because `ReaderPane`, `ReaderToolbar` and `InviteCard` called `useAppState()`. A whole-state read under the reader also rendered it on every toast and progress tick. Each now selects the fields it shows and reads the rest through `useGetState()` when a handler runs, and the toolbar is split into memoised parts, so a move renders only the buttons whose label changes. `src/components/reader/renders.test.tsx` counts the renders per component, as `list/renders.test.tsx` does for the list.
- A component that reads no state still renders with its parent: `ReaderHeader`, `ReaderBody` and `NoteBand` needed `memo` once the pane rendered less, and a lazy component (`lazy.tsx`'s `Lazy`) renders with its parent unless it is wrapped in `memo` too.
- `memo` on a child is useless while its parent passes it a closure made in each render: the list rows' mark box and toggles took `onToggle={() => onToggleFlag(row)}`, so the two rows a move touches rendered all their controls and icons, 22 of the 47 renders a move made in the jsdom count. They now take the row's own stable handler with the value to call it on (`target={row} onToggle={onToggleFlag}`), which is what lets `memo` skip them; a custom comparison that ignores the callback would have kept a stale closure instead.
- Moving a module behind a dynamic import can add files to the build: rolldown puts a module imported by both the first paint's graph and a lazy chunk into a shared chunk of its own, unless it already sits in one with the same importers. Making `ConfigProblemBanner` lazy split `interop.ts` and a lucide icon into two new chunks, and left the first paint heavier. The reader's Copy menu moved into the rare views' chunk without new files once it took its copy action as a prop instead of importing `interop.ts`: check the file count of `pnpm build` after each lazy move, not only the pre-paint bytes.

## Folding a one-shot command's requests into one (2026-12-10)

- `mp list-messages` cost a `mailbox.list` and then a `message.list` per mailbox, each a full round trip through the dispatcher, because the client resolved the `--mailbox` name itself. An optional parameter on the method the client already called first (`mailbox.list` with `messages`) answers the whole listing in that one request, and stays compatible both ways: an older daemon ignores a parameter it does not read and answers what it always did, so the client tells the two apart by the missing `listings` member and goes on with the older requests at no extra cost, where a new method would cost an older daemon a `-32601` round trip first.
- The daemon resolves the name with the same `pick_mailbox` over the same sidebar rows the client used, and refuses an unknown one in the same sentence, so the refusal the user reads did not move; `tests/cli_round_trips.rs` checks both sequences and the bytes printed against a proxy that strips the new parameters, which is how an older daemon answers.
- Count requests with a line proxy on the fixture's socket (rename `daemon.sock`, listen in its place): it sees every connection a command opens, which the daemon's own counters cannot attribute to a client.
- Folding N answers into one moves the 16 MiB response cap from each answer onto their sum: a whole-account listing whose mailboxes each fit was refused `frame_too_large` once they shared one answer. A folded request needs a fallback to the unfolded requests on that refusal, keyed on the error code; the daemon builds and encodes the whole answer before it measures it, so the refusal itself costs the full read.
- A tokio multi-thread runtime starts its workers when it is built, one per core, before `main` sends anything: on the 12-core server, 12 `clone3` calls and about half the time from `exec` to the socket's `connect` for a command that then sends two requests on one connection. A command whose work is only those requests runs on `new_current_thread` (`main()` in `src/main.rs`); the others keep the multi-thread runtime, because the daemon and the TUI need it and engine code reached from a command may call `block_in_place`, which panics on a current-thread runtime. `tests/cli_round_trips.rs` reads the client's `Threads:` from `/proc/<peer pid>/status` as its first request reaches the proxy, so a command moved back to the larger runtime fails there.

## A Graph listing that feeds a not-found decision fails at its bound (2026-12-10, PERSO-250)

- A Graph lookup or folder listing that feeds a "gone" or "missing" decision fails at its page or depth bound instead of returning what it has, because a partial list reads as "gone": the old 8-level folder walk let the catalogue mark deeper folders missing.
- A depth bound sits at the server's own limit (Exchange Online: 300 folder levels), so the error never fires on a real account and the walk stays a loop, not recursion.

## A bracketed-first fallback hides a bare twin (2026-12-10, PERSO-247, PERSO-248)

- Every lookup of a Message-ID in the store asks for both bracketings and merges them, because copies of one message can differ in bracketing and a lookup that tried the bracketed form first, and the bare one only when that found nothing, left the bare copy unreachable and its twin unnamed.
- One shared helper (`find_by_message_id`) carries the rule: review found the same fallback copied into the notes listing and the sent-copy lookup after the resolver was fixed.

## A ratatui `Table` given every row of the list builds and scans them all on each frame (2026-12-10)

- `render_email_list` built a `Row` for every visible entry and let `Table` scroll to the selected one, so a frame cost grew with the mailbox: 13 ms of the 13.2 ms frame at 10 000 conversation rows went to building rows (formatting the subject, contact and date cells) and to the table walking them, against 0.18 ms for the rest of the frame.
- The list now builds only the rows `list_window` returns. With a fresh `TableState` and offset 0, ratatui 0.29 shows rows `start..start + height` where `start = selected + 1 - height` once the selected row passes the first page, and 0 before it. Handing the table that slice, with the selection at `list_index - start`, draws the same cells as handing it every row.
- A member's tree glyph depends on the row below it, so the window takes one row of lookahead for `places` and drops it before building the rows.
- `list_window_tests.rs` keeps the full build behind the test-only `FULL_BUILD` switch and compares the two buffers cell by cell. A window with one extra row above draws the same frame, so only the bound test catches it; a window one row short, or one without the lookahead row, fails the comparison.
- `ui::list_rows_built()` reports the rows the last frame built. The bound test and the harness's `tui.rows_built_per_frame` read it.
- The harness runs the TUI from its own build, so a paired run times the TUI of both sides only with `--old-tui`, a `perfbench` that `scripts/bench/build-old.sh` builds from the old commit with this tree's harness.

## An op names its mail, not only its row (2026-12-10, PERSO-251, PERSO-249)

- SQLite reuses the highest deleted rowid, so an op owed to the server records its mail's Message-ID and the hold-back and rollbacks skip ops made for another mail; a row id alone can point at a newer mail.
- An address read outside a commit's transaction is re-checked inside it, on mailbox and Message-ID only: a sync can rebind a moved message's placeholder UID without the op going stale, and checking the UID dropped valid stars (found in review).
- A stale address is a skip, logged as one, not an error logged as a failure.

## On the preview harness, desktop startup grows with the mailbox through the fixture, not the app (2026-12-10)

- From 1,000 to 50,000 messages, `startup.interactive` grows by about 1,575 ms, and two costs of the harness account for all of it: the seeded generator (`fixture-gen.js`, about 900 ms more) and the fixture backend building the `list_messages` answer with its conversations (`conversationListing`, `strip`, `noted`, the address parsing, about 750 ms more). The app's own phases (module evaluation to `subscribe_events`, the bootstrap's `Shell` render, the list render after the answer) stay near 270 ms at every scale.
- The first requests already go out in parallel waves: one `setting_get`, then seven requests with `subscribe_events`, then the seven loads the bootstrap unlocks, `list_messages` among them and not behind `list_accounts`. The longest chain is three round trips.
- A cold page load (the browser's first) overstates the app's costs: `shortDate` builds an `Intl` formatter per row and took 145 ms cold against about 20 ms warm. `scripts/perf/startup-trace.ts` loads the page once untraced before it traces, and gives the phases, the waterfall and the long tasks per scale; run it before choosing a startup change, since `startup.interactive` alone cannot tell the app from the fixture.

## A cached date formatter fixes its time zone, and the shell can draw before the bootstrap only for a returning user (2026-12-10)

- `Intl.DateTimeFormat` reads the system time zone once, when it is built; `toLocaleTimeString` builds a formatter per call and so follows a zone change, at about 60 ms per 600 dates against 15 ms for a reused formatter (Node, fresh process); the first formatter of a page also loads the ICU data, which a cached formatter pays too, so with the 23 rows the virtualised list renders the gain is a few ms per start and shows only in the count `startup.date_formatters` (23 to 1). `shortDate` in `src/components/list/format.ts` builds three formatters once with `timeZone: "UTC"` and feeds them `Date.UTC` of the local wall-clock fields read at each call, so the output matches the per-call version in every zone and follows a change of zone without a cache key; `format.test.ts` compares both over seven zones and switches `process.env.TZ` mid-test, which a plain cached formatter fails. `Date.UTC` maps years 0 to 99 onto 1900 to 1999, so the date is set with `setUTCFullYear`.
- The wall-clock shift is exact only for a calendar whose day is the Gregorian civil day. An astronomical calendar dates the instant: `ar-u-ca-islamic` in Asia/Kathmandu gives "30 Rajab" for 2026-01-18T18:43Z per call and "1 Sha'ban" through the shifted UTC formatter, and so in every zone 5 h 30 min or more from UTC. `shortDate` reuses the formatter only when its resolved calendar is `gregory`, `buddhist` or `japanese`, the calendars `format.test.ts` compares, and takes the per-call path for any other (islamic, chinese, dangi, persian, hebrew); a calendar added to that set needs its locale in the test's comparison. `shortDateIn(locale)` exists so the test can name a locale, since the default one is fixed per process.
- The desktop shows the shell before the bootstrap only when the connection is `connected` and `Prefs.hadAccounts` says the last bootstrap served an account (`screenFor` in `src/app/state.ts`). The Tauri side reports `connected` only after the version handshake and its own first bootstrap (`session.rs`, the `ConnState::Ready` assignment), so an unreachable daemon or a version mismatch never draws a pane first; a first run keeps the connecting screen, and at startup a bootstrap without accounts waits for the config's first read before choosing between the shell and setup. That wait ends for the session once a bootstrap serves an account or the config answers (`AppState.screenSettled`): on the Mail view the config is never read, so a later removal of the last account (`config.changed`, or a resync with no account) would otherwise swap the live shell for the connecting screen until `config_get` answers. `src/components/screens/startup.test.tsx` watches with a `MutationObserver` that no `[data-pane]` is ever added before those screens.
- A user with `hadAccounts` who removed every account and `config.toml` since the last start still sees the empty shell, then the connecting screen, then setup; the next bootstrap clears the pref.
- On the preview harness the fixture answers `subscribe_events` one microtask before the bootstrap, which hides any work the app does before the bootstrap; `MP_PERF_DAEMON_DELAY=<ms>` holds the bootstrap and every daemon answer back by that delay and reports `slow<ms>.startup.shell_paint`, `bootstrap_event` and `shell_lead`. The harness seeds `hadAccounts: true`, as a returning user. `startup.app_interactive` subtracts the generator and the fixture's answer computation from `startup.interactive`, which is the metric to read for an app change.

## A file the index skips is still named by every command (2026-12-10, PERSO-298)

- A draft file that does not parse is left out of the drafts index, so every command that answered from the index alone (validate, a selector, discard) said "no match" or "nothing to validate" for a file the user could see; the skipped list is part of each answer and each lookup.
- On a `Vec` field, ts-rs `optional` needs `ts(as = "Option<Vec<T>>", optional)`.
- A pre-daemon parity row whose intended output changed gets its oracle rewritten for exactly that change, with the reason in a doc comment, never a looser comparison.

## A latency bound in a test needs a ratio and a floor (2026-12-10, PERSO-424)

- A latency bound in a test is a ratio to work timed in the same run plus an absolute floor, never a fixed number of milliseconds alone, and never the ratio alone: a serde yardstick slows only once the cores are oversubscribed, while cross-process reads slow earlier, so at middling load the ratio drifts without any regression.
- A drain that waits for a marker event keeps waiting through its short read timeouts until the marker or a deadline; breaking on the first quiet interval fails whenever the writer is starved.

## A blob write is an fsync, and a batch's fsyncs wait on the disk together (2026-12-10)

- About 95% of a new message's ingest time was its blob files: three per message with raw bytes (body, raw, attachment), each written to a temporary file, synced with `sync_all` and renamed into place one after the other. With the blobs on tmpfs the same ingest took 5 to 15 ms instead of 130 to 240 ms.
- `BlobStore::write_many` writes a batch's blobs from up to 16 scoped threads (std only), and `ingest::stage_blobs` stages a whole fetched batch before `ingest_listed_staged` commits its rows one transaction per message. The syncs are the same in number (3 per message) and still precede the renames, which precede the commit; they only overlap in time.
- A staged blob can disappear before its row commits: an earlier row of the same batch may release the blob's last reference, and `Unreferenced::remove` deletes the file after that commit. `commit_staged` checks each staged file exists just before it opens the transaction and writes it again when it is gone.
- `BlobStore::write` used to take any existing file under a blob's name as stored, so a damaged blob stayed damaged forever although `read` detected it by hash. A write that finds its blob stored now keeps the file only when `fs::metadata` shows a regular file of the blob's length: one `stat`, whatever the blob's size, and a truncated, grown or emptied file is written again.
- A same-length corruption passes that check. `read` finds it by hash, and `BlobStore::repair` replaces it: `ingest::restore_body` calls it when a message is opened and its body does not read, and it compares the stored file with the bytes in 64 KiB chunks. That compare stays off the ingest path because dedup hits are common (Gmail's Inbox and All Mail, a server-side move, a UIDVALIDITY reset) and it reads the whole file: about 30 to 100 µs for a blob of about 8 kB from the page cache, but 7 to 13 ms warm and 240 to 330 ms cold for a 25 MiB attachment.
- A batch's parsed messages are staged under a byte budget (`ingest::STAGE_BYTES`, 8 MiB, split by `ingest::stage_ranges`), so a batch of twenty large messages holds one parsed message at a time, as the one-message-at-a-time ingest did; staging the whole batch at once raised the peak resident size from about 730 MiB to 1.2 GB on twenty 25 MiB attachments.
- Linux test binaries interpose `fsync` and `rename` (`src/store/blobs/durability.rs`) to record the real calls, so a test that orders a row's commit after its blobs' syncs fails when the sync is deleted; a marker recorded beside the `sync_all` line stayed green without it.
- rusqlite is built without its `hooks` feature, so a test that orders commits among other events registers `sqlite3_update_hook` and `sqlite3_commit_hook` through `rusqlite::ffi` on `conn.handle()`, as `every_row_of_a_batch_commits_after_its_blobs_are_durable` in `src/sync/engine.rs` does.

## A client's refresh must start after its request (2026-12-10, PERSO-258)

- Joining a tick in flight returns data read before the request; a client pass waits for it and runs one that starts after it asked, while the daemon's own ticks may still join.
- When passes with different bounds share one run, the one that waited never rides a smaller bound than it asked for; it waits that run out and takes the slot itself.

## Store connections on the daemon's read path (2026-12-10)

- SQLite's unix VFS does not close the descriptor of a closed connection while another connection of the process holds a POSIX lock on the same file; it parks it and hands it to the next open of that file. A daemon whose pool keeps the store open therefore grows one descriptor per store opened and closed beside the pool, which is how parallel `mp show` rounds left 22 to 24 descriptors on one database. Count opens, not descriptors, to find the opener.
- `ready_account` probed the store with a read-only `Connection::open_with_flags` on every `message.list` and `mailbox.list`. That open bypassed `Store::open`, so a counter on `Store::open` alone missed it; strace with stacks (`strace -k -e openat`) named it.
- A read through the daemon reaches the pool by file identity: `store::pool::read_store(path)` looks up the live pool registered under the file's `(dev, ino)` and only opens a store when no pool serves that file, so a CLI path and a test keep working unchanged.
- rusqlite's statement cache holds 16 statements by default, fewer than the daemon's reads use between them; a request mix then evicts a read's statements before it comes round again and every request compiles afresh. Pooled connections set 64. A test that runs each read twice in a row misses this: run every read once, then measure the second sweep.
- `unchecked_transaction` compiles `BEGIN` and `COMMIT` or `ROLLBACK` on every call; `Store::cached_transaction` takes them from the statement cache.
- The counters behind `perfbench counts` (`store::counters`) count prepares through `sqlite3_trace_v2` at a statement's first step, so a cached statement that is reset and run again is not counted; that makes "prepares per request" exact and independent of the machine's load.
- Under the read pool a store read can fail because the store is only busy, where `Store::open` failed only on a broken file, so a caller that answered a failed open with a default now answers a 30-second wait with less: a sidebar of the configured mailboxes alone, an empty Drafts list, outbox badges at zero. `read_account_store`, `indexed_drafts`, `draft_count` and `outbox::counts_for_account` therefore return the error; a method whose answer stands for the account's whole set (`mailbox.list`, the combined listing, `resolve_mailbox`) answers it, the outbox publish keeps the counts it holds, and `Catalogue::load` falls back with a warning naming the account and its caller (`#[track_caller]`) for the readers where fewer folders cost a pass, not a wrong screen. `ReadPool::open_with_wait` is the test seam that makes the timeout 50 ms.
- No write, fetch or send takes its server folder from `Catalogue::load`, which borrows the read pool and, on a busy pool, names the folder the configured mailboxes alone would guess. A path that writes a server folder's name into an op or fetches from one reads the catalogue on the store it already holds (`Catalogue::from_store`: the mutation in `mutate_with`, the post-send flag) or with `Catalogue::try_load` and fails (`message.fetch`, a hit's server copy). The readers left on `load` include more than display: `message.search_server` (`search_request`) picks the folders it searches with it, so on a busy pool a server search can examine a guessed folder, and sync, the account runtime and discovery (`sync.rs`, `runtime/account.rs`, `discover.rs`) pick folders with it too.
- A synchronous read that borrows the pool inside an `async` handler would hold a thread of the daemon's runtime for the whole 30-second wait of a busy pool. Sending every such read to `spawn_blocking` (`methods::read_off_thread`) costs about 60 µs a request on a free pool, a third of a 0.15 to 0.2 ms `message.get`: a paired A/B at 5k measured `message.get` 1.21 to 1.47 times slower and `message.html` 1.19. The wait therefore happens in the pool: `checkout` takes a free connection under its mutex and returns, and only a borrow that finds none waits, inside `crate::blocking::in_place`, which calls `tokio::task::block_in_place` on a worker of a multi-thread runtime and waits as is anywhere else (a current-thread runtime refuses `block_in_place` with a panic). Every borrow is covered, inline or hopped, and `read_off_thread` stays for the reads whose own SQLite takes milliseconds. The tests in `methods::pooled` (`while_busy`) run the request in a task of a one-worker multi-thread runtime beside a 20 ms sleeper task and read the sleeper's flag in the request's task, so a borrow that waits on the worker leaves the flag unset.
- Moving a reader onto the pool removes its open but not its prepares: each `query_row`, `execute` and plain `prepare` under it still compiles per call. The count tests (`daemon::methods::pooled::second_run`) found three such statements behind `calendar.view` and `event.get` alone (`calendar_visible`, `get_event`, `get_series`), and one behind `send.outbox_list` (`outbox::rows_in_states`).

## The TUI's preview read is dispatched before the frame and keyed by its row (2026-12-10)

- `ui::view` reads nothing: `ui::prepare` runs before each draw, lands the preview answers that came back and sends the next read with `Session::dispatch`, capped at `PREVIEW_BODY_LIMIT` through `message.get`'s `body_limit`. A read inside the draw made the first frame wait for, and carry, the whole body of the Inbox's first row.
- An answer carries the `BodyKey` (account, row, list generation) it was sent for, and `take_preview_answers` drops one whose key is not the current one, so a slow answer never paints over the row the cursor moved to. One read is in flight at a time: the session serves calls in order, so a second read would only queue behind the first.
- A test or harness that looks at the pane right after a step calls `App::settle_preview()` (test-support), which waits for the read; `golden_frames::render_buffer` does it, and `golden_frames::draw_only` draws without it, to prove a frame sends no read.
- While a read is out, the run loop polls input every 4 ms, and those short polls are not idle ticks: the status and spinner tick follows `event::IdleTick`, which is due only after 250 ms with no terminal input, so steady typing never ticks.

## A row-value comparison never matches a row whose column is NULL (2026-12-10)

`(date_sort, id) < (?1, ?2)` is NULL, not true, for a row whose `date_sort` is NULL, so a keyset page written as one row-value comparison silently skips every undated row, and a walk from the top never reaches them.
`ORDER BY date_sort DESC` still sorts those rows last, so the full listing and the keyset walk disagree only on stores that hold a legacy undated row.
`store::window` reads them with statements of their own (`date_sort IS NULL AND id <= ?`) and continues a walk from the dated rows into them, and its tests list a NULL row against the full listing.

## A tooltip loaded on demand swaps its trigger for a new element, and base-ui's trigger takes `disabled` for itself (2026-12-10)

- The sidebar's tooltips were in the first paint because `ui/sidebar.tsx` imported `ui/tooltip.tsx` and `ui/sheet.tsx` statically, which pulled base-ui's Tooltip and Dialog, floating-ui's positioning and the popup store along: 98 modules, about 36 kB gzip of the first paint once rolldown had grouped them. The Sheet branch of `Sidebar` was unreachable, since `useIsMobile` and the shell's narrow layout share the 760 px edge and the narrow layout renders the sidebar with `collapsible="none"`, so it was removed rather than made lazy.
- `lazyModule` in `shell/lazy.tsx` loads a module a component draws with only once loaded, registered with the idle preload like the lazy dialogs. `SidebarMenuButton` draws its plain button until `ui/tooltip-layer.ts` has loaded, and starts the load on the first pointer enter or focus.
- Wrapping the button in `TooltipTrigger` once the chunk arrives renders a new `<button>`: React cannot keep the DOM node when the element type above it changes. The hook records whether the old button had the focus or the pointer, gives the focus back with `preventScroll`, and dispatches the `mouseenter` that base-ui's hover handler listens for, so a hover or a tab that landed during the load opens the tooltip as it would have.
- A browser clicks only the node that took the press: a swap between `pointerdown` and `pointerup`, or between Space's `keydown` and `keyup`, gives no click at all (headless Chromium 159, mouse and Space alike). The button is therefore not drawn again while it is pressed, nor until a `setTimeout(0)` after the press ends (the pointer's release or cancel, a `pointermove` with no button down, the key's release, a blur of the button during a key press, or of the window), so the click lands on the old node first. A touch tap's click comes later, after that timer, and lands once on the new node. jsdom runs no focus on `mousedown`, so a test that wants the focus a press gives calls `focus()` itself.
- Checking for a press when the chunk's promise resolves is not enough: between `setModule` and React's commit lies a gap, a scheduler task away, and a press that starts there reaches no check made at arrival, then loses its click to the commit. The press is React state, set by the event that starts it, and the render reads it beside the module: a discrete event's update renders first and alone, and whichever render commits later sees both, so the decision is made at commit time. What the commit must carry over (the focus, the hover) is read in the old node's ref cleanup, which React runs during the commit before it removes the node. Read when the chunk arrives instead, it missed a focus that reached the button in the gap. A test reaches the gap deterministically by letting the chunk resolve and pressing inside one `act` scope, which holds React's work until it exits (`arriveWith` in `sidebarTooltip.test.tsx`).
- user-event keeps its pointer on the element it last hovered, so after such a swap `user.unhover` sends the leave to the detached button. A test sends `pointerleave` and `mouseleave` to the new button with `fireEvent`, which is what a browser does for the element under the pointer.
- base-ui's `TooltipTrigger` takes a `disabled` prop for itself: it disables the tooltip and does not pass it on, so a `disabled` `SidebarMenuButton` with a tooltip rendered an enabled button. The trigger now draws `<button type="button" disabled>`, and `sidebarTooltip.test.tsx` compares the rail's markup with and without the tooltip layer.
- The `TooltipProvider` stays in the first paint, about 2.9 kB gzip with `FloatingDelayGroup`: it wraps the whole app, and adding it later would change the element type at the root and remount the tree.

## A renamed blob is durable only once its folder is synced (2026-12-10)

- `sync_all` on the temporary file makes the bytes durable, but the rename that names the file lives in the folder that holds it, and a fan-out folder that `create_private_dir_all` just made lives in its parent. `BlobStore::write_hashed` therefore notes which of `ab/cd`, `ab` and the blob root do not exist before it creates them, and after the rename fsyncs `ab/cd`, then the parent of each level it created. A dedup hit syncs no folder unless a level on its path is still noted (below), and a failed folder sync fails the blob's write but keeps the renamed file, which a concurrent dedup hit may already rely on.
- A level that exists is not yet a durable level: a writer that finds `ab/cd` made a moment ago by another writer, before that one synced `ab`, would return and let its row commit first. So `write_hashed` notes each level in the process-wide `UNSYNCED_LEVELS` before creating it and drops the note only after the level's parent sync succeeds; a writer whose path crosses a noted level syncs that level's parent itself, and a level whose parent sync failed stays noted for the next writer, a dedup hit included, which reads the notes from the path strings and touches the disk only when one is on its path. The order is the guarantee: note before `mkdir`, and read the notes after the `is_dir` look, never before, or a writer can find a level made between its read and its look and owe nothing; the test holds sit inside `level_exists` and `create_levels`, so a mutant that moves the call moves its hold too. A set of levels already synced would have cost a parent sync on each level's first use after every start; the set of unsynced ones is empty in the steady state. Another process creating the same level at the same moment stays outside it.
- On a fresh store nearly every blob creates its `ab/cd` and most create their `ab`, so `ingestbench --messages 40` made 473 `fsync` calls against main's 131 before the noted levels existed: 120 blob folders, 120 `ab` and 97 blob roots for the created levels, one for the root's parent, and 4 left over, most likely from workers that found the same level missing at the same moment and each synced its parent. With the noted levels it makes 490 (472 to 475 against 490 to 491 over five runs each): a worker that crosses a level another worker noted and has not yet synced syncs its parent too, a steady extra of about 17 on a fresh store, paid once per level and bounded by the workers active while it is new. Once the store holds far more than 65,536 blobs, a new blob almost always lands in an existing `ab/cd` and costs one folder sync.
- Issued from the `write_many` workers, the folder syncs wait on the disk together: 0.40 ms more per ingested message (median of 8 pairs, 0.30 to 0.57, load about 4.5) on the home server's NVMe, against the 5 to 6 ms the Python directory-fsync probe of the batched blob writes predicted on a loaded machine.
- `durability.rs` records a folder sync from the interposed `fsync` when its descriptor names a folder under a recording root (`DurabilityEvent::DirSynced`), and `fail_dir_syncs` makes that folder's `fsync` fail with `EIO`, so a test sees a deleted or failing folder sync on Linux. On macOS the store records the event after `sync_all` returns, which cannot see a deleted call.

## A rebuild's orphan sweep is safe only while no other connection to the new file exists (2026-12-10)

- `sweep_orphan_blobs` reads the retained set once, then deletes every file it does not name and every folder that emptied. Any writer beside it loses: a blob whose row has not committed, a blob whose row commits during the walk (the set is a snapshot), and a writer's fan-out folder made empty a moment before its `.tmp` goes in (`ENOENT` on create). The module docs called the cost "a refetch", which is wrong for an outbox raw blob or a draft.
- Locking the blob writers would cost every write. The exclusion sits in `Store::open` instead: a per-file `RwLock` (`REBUILD_GATES`), shared to open a usable file, sole to create or rebuild one, so no connection to the new file, and with it no row to write a blob for, exists until the rebuild returns. The blob write path takes nothing, and the same gate stops two first opens from both deciding the file is unusable and rebuilding it side by side. Without it, six threads passing a `Barrier` into `Store::open` on a version-stamped store made some opens fail outright ("creating store schema v8: table meta already exists", "setting journal_mode = WAL: database is locked", "Database lock protocol error"), and an open that succeeded could hold a connection to a file another open had already deleted; `opens_that_find_a_store_unusable_at_once_rebuild_it_once_and_share_the_file` checks that all six share one file.
- The gate guards a generation count that a sole holder moves only when it goes on to create or rebuild the file, before touching it; a sole holder that re-judges and finds the file usable returns without moving it. So an open that waited re-judges the file only when someone else created or rebuilt it, or tried to, meanwhile, and a corrupt file's `integrity_check` is not walked twice.
- The gate is per process. Only the daemon opens a store, one daemon per data directory, and its shutdown settles requests before it unlinks its socket, so a second process writing beside a rebuild is the tail of a dying daemon, whose rows go to the unlinked old file anyway.
- The durability holds in `blobs/durability.rs` fire on Linux too (`Stage::Created` is compiled into every test build), so a test can stop a writer between `mkdir` of its level and the `.tmp` create; `rebuild::sweep_held` stops a sweep after it read the retained set.

## Ingest compiled about 20 statements per message (2026-12-10)

- `Connection::execute`, `query_row` and `prepare` compile their SQL on every call, and so does `unchecked_transaction`, whose `BEGIN DEFERRED` and `COMMIT` go through `execute_batch`. Only `prepare_cached` keeps the compiled statement, keyed by its SQL text, so a text built with `format!` finds it as well as a literal does.
- A steady sync batch compiled 20.5 statements per new message and 28 per message written again, each with a body, a raw and an attachment blob: the transaction, the row, its threading lookups, both full-text indexes, the blob references and refcounts, and the `ingest_failures` clear. `commit_staged` now opens its transaction with `Store::cached_transaction`, and every statement on the path goes through `prepare_cached`, so the batch compiles none after its first messages.
- rusqlite keeps 16 statements per connection by default, fewer than the 20 or so distinct ones a message runs, so caching them all at that size would only evict them in turn. `apply_pragmas` and the in-memory store set `store::STATEMENT_CACHE` (64) on every connection, the writer included; before, only the read pool set it.
- A cached statement survives a schema change: rusqlite prepares with `sqlite3_prepare_v3`, which recompiles a statement on its next step when the schema it was compiled against has changed. The cache belongs to its connection and is dropped with it, and a statement is reset when it returns to the cache, so it holds no lock that would stop a `DROP TABLE`.
- `counters::recording` collects the SQL of each statement compiled on the thread while it runs, and `ingest::tests::a_steady_sync_batch_compiles_no_statement_per_message` names any statement that compiles per message.

## The opening mark guards a store only where a start is marked, and a swap starts accounts too (2026-12-11)

- The store methods refuse an account with `-32006` `opening` only while `daemon::opening` holds its name; with no mark, `ready_account` asks the read-only probe, which calls a valid file `ready` before any runtime has opened it, and the method opens the store on the request path: a second integrity check beside the runtime's, or a rebuild of a file the runtime is about to rebuild.
- The daemon's start marked each account before it served, and `config::reconcile` started added and changed accounts through the same `start_account` with no mark, so after a `config.reload` that added an account `account.list` said `ready` and `mailbox.list` blocked on the store's first open, and after one that changed an account `daemon.status` said `ready` and the store methods served it before its start had reseeded it and run the owed block move.
- `reconcile` now takes `opening::begin` for every added account before it installs the configuration, and for each changed account just before its own `stop_account`, each mark held until that account's start has settled. Marking every changed account up front refused the later ones while the earlier ones retired (up to `RETIRE_BOUND`, 60 s) and restarted, though their old runtimes could still serve them. `tests/daemon_store_opening.rs` holds a reload's start at the store's first open (added account) and at the commit hold (changed account, whose file the daemon has already checked, so the open hold does not fire again), and checks that a second changed account stays `ready` while the first one's start is held.
- The set holds names, not counts, so a mark's drop ends any other mark on the same account. The startup task's mark is moved into `start_configured` and dropped there under its shared hold on the swap lock: dropped by the task after that hold was released, it could end the mark a swap waiting on the lock had just taken for the same account.

## Opening a message: where the repeat work was (2026-12-11)

- `message.get` never parses MIME: the body it answers is the stored plain-text `body` blob. The parse sat in `message.html`, where an IMAP row has no `html` blob, so every request read the raw blob (up to 10 MiB), checked its hash and ran the full `parse_rfc822_to_fetched_email`, attachments decoded, to answer the markup the previous request had answered. A plain message paid the same read and parse only to be refused with `-32602`.
- `read_cmd::shown_message` called `read::load_body` whatever the caller wanted, so `message.get` with `body: false` read and decoded the body blob and then dropped it. `shown_message_with(.., with_body)` skips the read; `store::blobs` counts the reads of the calling thread under `cfg(test)` (`reads::on_this_thread`), which is how `a_headers_only_get_reads_no_blob` proves it.
- `markup_cache` keys an entry by the account, the row and the hashes of the row's `html` and `raw` blobs, read from the store on every call. A blob's hash is the hash of its bytes, so a row id reused after a delete, another account's row with the same id and a store replaced by a reload all miss without any invalidation hook; a body fetch writes the `body` blob, which the markup does not come from. It caches "no markup" too, which is what lets a plain message's second request skip the parse.
- A rendition whose markup names `cid:` also depends on the attachment blobs it embeds, which the hash key does not name: the inline backfill can classify a row's references after the first request, and a reference's `content_id` decides which image goes where. The entry keeps the list `read::inline_references` answered when it was made, and a hit lists it again, two queries and no blob, and answers only when the two are equal (`a_repeat_html_request_with_inline_images_reads_no_blob`).
- A byte budget alone does not bound the entry count: 16 MiB held about 80k entries for tiny markups, and a scan of a `VecDeque` under the one global mutex took about 82 µs per lookup at that count. A hash map into a slab of slots linked in recency order, standard library only, takes about 0.1 µs at the 4096-entry cap and 0.3 µs at 79.5k (release build, 64-hex keys).
- The hash key makes a removed account's entries unreachable, not free: they held their bytes until newer entries pushed them out. `config::reconcile` calls `markup_cache::forget_account` for each account a reload removes.
- A hash key does not cover a missing file: `read::html_of` answers `None` both for a message without markup and for a blob it could not read, and a repair writes the file back under the same hash. The cache therefore keeps only what `read::html_of_read` read from files that were all present (`a_raw_message_that_failed_to_read_is_read_again`).
- A client that measures a daemon right after the handshake gets `-32006` until the account's store is open; a request loop that does not check the answers times that refusal (perfbench's `until_ok` waits for it).
- The cache is process-global, so a test that counts blob reads must ingest a raw message no other test uses: two tests with the same bytes share an entry and the second one reads nothing on its first call.
- The CSP is applied after the cache, on every call, since it follows the live `[reader] remote_images`; the entry is the rendition with its images embedded and its charset declared, before the CSP tag.
- A new optional request key is safe towards an older daemon only because `message.get` and `message.html` do not reject unknown keys; the client tells an older daemon by what it answers without the key: no `note` in a `message.get` answer, and the old `-32602` refusal for a plain message's `message.html`.

## A moved row's uid is a placeholder until the server answers (2026-12-10)

A move or a block commits the row in its new mailbox with `uid = -id` (`pending_ops::apply_move`), so a test or an event builder that reads a row's uid after the move reads the placeholder, not the server UID it had.
The `list.patch` block test reads the uids before the block for that reason, and a patch `remove` names a row by `id` and `ord`, which survive the move.

## An event a write publishes is built after the answer, by one ordered publisher per account (2026-12-10)

- The first `list.patch` was built on the request path, before the answer, and counted the mailbox for its `total` (`SELECT COUNT(*)` over the covering index, 2.1 ms at 50,000 rows, twice for a move): a flag change got 1.3 to 1.5 times slower at 5k and 3 to 6 times at 50k. A write now hands a job naming its rows to its account's publisher (`daemon::list_patch::enqueue`) once it committed and published its old events, and answers; `total` comes from `mailbox_totals`, which insert, delete and move triggers on `messages` keep and `ensure()` heals and backfills.
- A patch read on the writer's thread after the commit but before the event takes its revision can be published after a later writer's patch on the same row, and a client ends on the older state. The publisher reads each job's rows when it publishes it, one job after the other, so every patch carries state at least as new as the one before it, whatever order the jobs arrived in. That makes the read, not the job, the source of truth: a job names rows and the mailboxes it touched, and carries no flag or place of a row beyond the `ord` a `remove` needs once the row has left.
- The order test cannot hope for the race. `list_patch::hold` stops an account's publisher, the test commits two writes and hands over their jobs in the opposite order, then releases it and `flush` waits for the queue; the same seam lets the settle test drain its events once they are all out.
- A move that adds or removes a second copy of a message in a mailbox changes the `key` of the copy that stayed, so the publisher sends an `update` of every other copy in each mailbox a move, delete or block touched; only the replay test, which applies the patches to a window and compares with a fresh `message.list_window`, caught the missing update.
- `#[serde(other)]` on a unit variant gives an internally tagged enum a catch-all, so a client decodes a patch whose op it does not know (`ListPatchOp::Unknown`) and applies that op as a `reset`, instead of refusing the whole event.

## A unit test that checks a warning reads the one logger of its test binary (2026-12-10)

`log::set_logger` succeeds once per process, and every unit test of the library runs in one binary, so a second test that installs its own capture logger panics, or finds the first one's logger and sees nothing.
`crate::test_log::warnings(target)` installs one capture for the whole binary and filters it by target; a test calls it once before the code it checks, since a warning logged before the first call is lost, and tells its own lines apart by a name of its own (an account, a draft id).

## A sync pass's listing changes travel with its observations, and a reset reads the account's own mailboxes (2026-12-11)

- A sync pass reports the rows it lists through the `ObservationSink` it already carries for arrivals (`push_listed`), and the daemon hands the whole pass to the account's `list.patch` publisher as one batch (`list_patch::enqueue_listed`): one event per message would mean thousands of events for a first sync, while the ingest still commits one transaction per message.
- A store write that a sync or a repair runs on many rows returns the rows it changed (`MutatedRow`, read with the same `SELECT` or a `RETURNING`), so the pass can name them without a second read; a write that only returns a count can only be published as a `reset`.
- `JobKind::ResetAll` resets the mailboxes that `mailbox_totals` counts for the account named in the job. The drainer's test fixture (`reconcile::tests`) writes its rows under account `alice`, so a test that names another account gets no patch at all, which reads like a publisher that never ran.
- `tests/architecture_boundaries.rs` keys its allow-list of `Selector::for_message` calls by file and enclosing function: splitting a function that calls it (`restore` into `restore` and `land_restored`) fails the gate until the entry follows the call.

## A conversation patch joins the publisher's snapshot and fails on its own (2026-12-11)

- `fold_listed` opened its own transaction, which failed inside the publisher's read snapshot ("cannot start a transaction within a transaction") and took the flat `list.patch` down with it; it now joins a snapshot already open (`is_autocommit()`), and the publisher reads flat and conversation patches separately, so one failing never drops the other.
- The keyed fold first spelt its filter as `thread_id IN keys OR (thread_id IS NULL AND message_id IN keys)`, and without statistics the planner walked the whole mailbox off `messages_list` (26 ms per mailbox at 50,000 messages); picking the rows by id from a `UNION ALL` of one `messages_thread_mailbox` and one `messages_message_id` probe per key brings it to 0.03 to 0.4 ms, and `a_conversation_patch_read_probes_its_keys` pins the plan.
- A sync pass that names more than 200 rows of a mailbox drops them (`ObservationSink::push_listed`), and a dropped row may be a reply that changed a conversation in other mailboxes; the conversation path therefore treats any flat `reset` of the batch as a `reset` of every mailbox of the account rather than reading the rows it kept.

## A running pi takes notes through hc only as typed keys or a steering send (2026-12-10, PERSO-428)

- hc has no paste without Enter: `hc send` types the line and presses Enter, which steers a working pi into its current turn.
  A follow-up queued after the turn takes the line typed with `hc keys` and then `alt+enter`.
- `hc keys` types one key per argument and knows only `a` to `z`, `shift+<letter>`, digits, `space` and `/ . , -`, so `agent_send` falls back to the steering `hc send` for a line with any other character.
- Every `hc` call runs with `HC_TERMINAL_ID` removed from its environment: inside an hc terminal the variable makes hc wrap the text in an `<hc from="tX">` envelope, which pi then reads as another session's report.
  Every `hc` call from an mp process, the TUI's `hc run` tabs included, is built by `mp_core::agent_send::hc_command`, and its tests check the removal with `Command::get_envs`.
- After its first turn pi reports `done`, not `idle`, so `hc send --if idle` refuses an agent that is free; `agent_send` reads the status from `hc ls --json` itself and queues only for `working`, sending with a plain `hc send` for any other status.
- `hc send` to an agent that waits for an answer exits 9, while `hc keys` has no such guard, so the queued path reads `hc ls` a second time right before the keys and refuses a `blocked` agent.
  The code is `crates/mp-core/src/agent_send.rs`.

## The TUI cannot tell Ctrl+Enter from Enter, and a new key row reaches seven files (2026-12-10, PERSO-428)

- The TUI turns on no crossterm keyboard enhancement flags, so Ctrl+Enter arrives as a plain Enter, and the Herdr app remaps Alt besides.
  Ctrl+S gets through, because raw mode turns XON/XOFF flow control off, which is why the note prompt sends with Ctrl+S.
- A new help row or golden frame has to land in the `phase5_parity_gate` rows and their count (44 manual rows now), both baseline docs (`docs/baselines/pre-daemon/manual-keys.md`, `docs/baselines/phase5-manual-keys.md`), both key JSONs (`website/src/data/tui-keys.json`, `clients/desktop/src/keymap/keymap.json`) and the daemon golden twin `src/tui_tests/golden_frames_daemon.rs`, or `cargo test --workspace` fails on the one that was missed.

## The TUI folds patches only under the daemon's promise, and its tests wait for the publisher (2026-12-11)

- The daemon publishes `list.patch` and `conversation.patch` from one publisher thread per account after the call answers, so a test that hands a connection's events to `App::apply_event` right after `door.call` sees the `state.invalidate` without its patch and reads the list again; `src/tui_tests/patches.rs` calls `crate::daemon::list_patch::flush` before it drains the queue.
- `clients/tui/src/queries.rs` keeps the uid to `messages.id` index (`ROW_IDS`) in one process-wide map keyed by account and mailbox, so two tests in one binary that seed the same account and mailbox overwrite each other's ids and fail at random; the patch tests run under a `SERIAL` mutex and seed an account no other TUI test uses (`t3`).
- `Ok(patch) if self.apply_list_patch(patch) => ...` does not compile: a match guard cannot move a bound value (E0507), so the fold functions take `&ListPatch` and `&ConversationPatch`.
- A patch can arrive while a read of the list is in flight, and the answer may predate it; the TUI logs each patch of that mailbox and replays the log over the answer, as the desktop does, and drops the log past 64 entries for a full read.
- A settled sync reached the open mailbox's reload by two paths, `land_sync` and the `BgResult::Sync` arm; gating only one left every full sync reading the list again, so both go through `refresh_after_settled_sync`.
- `messages.id` has no `AUTOINCREMENT`, so deleting the newest row lets the next insert reuse its id; a test that tracks rows by id must set ids explicitly.
- `PRAGMA data_version` cannot tell the daemon of another process's writes while it holds pooled connections, so `list.patch.complete` excludes such writes in the protocol text instead of detecting them.
- A model client that folds patches must fold the pending ones before it picks the row of its next step; picking first made the model test act on rows an earlier step had removed.
- `Store::open` rebuilds a garbage file, so a test that needs a store that cannot be opened puts its path under a regular file, and one that needs a read to fail on an open store renames the `messages` table through a raw connection.
- A test that asserts no event arrives within a window must first wait for every patch the earlier change still has queued: the publisher sends after the call answers, so a clear's trailing `conversation.patch` landed in the next step's silent window (`tests/daemon_notes.rs`).
- `note.set` on a message that already has a note returns that note by the same id, so a model client that files ids by the call must file each one once, by the state the call returns.
- Never let a build of the tree run while a planted fault sits in it: a proof run or another agent's build then tests the broken code as the branch's.
- A temp file name of `<target>.mp-tmp.<pid>` is shared by every thread of one process; `write_atomic` adds a process-wide counter, since two threads saving one draft removed each other's temp file.

## clap has no headings for subcommands, so `mp --help` groups them in its template (2026-12-11)

- clap 4.5 offers `next_help_heading` for arguments and `subcommand_help_heading` to rename the one `Commands:` block, but nothing that splits subcommands under several headings (clap issue 1553).
  `cli_command` in `src/main.rs` therefore renders `COMMAND_GROUPS` into the top-level `help_template`, with clap's header and literal styles, which anstream strips when stdout is not a terminal; `{positionals}` and `{options}` keep clap's own layout below the groups.
- The `help` subcommand exists only once the command is built, so the template is read off a built clone: building the command `get_matches` runs would fix the subcommands' bin names before argv names the binary.
- Every walker of the help surface (`tests/cli_help_snapshot.rs`, `tests/daemon_read_only_methods.rs`, `scripts/capture-cli-help.sh`) recurses into the names under `Commands:` or any `<Topic> commands:` heading; a top-level heading that does not end in ` commands:` would silently end the walk at the top screen.
- `cargo test --workspace` stops at the first test binary that fails, so a flaky lib test hid the failing help walk in `daemon_read_only_methods`; run with `--no-fail-fast` to see every failure.

## Nested commands: the oracle, an old name that is a new noun, and two help and capture traps (2026-12-11, PERSO-436, PERSO-437)

- A parity row that changes command names needs two translations: `oracle_argv` in `tests/support/parity.rs` hands the pre-daemon oracle the argv under its old names, and `todays_command_names` spells the command names in its output as today's before the byte comparison.
- A word that is both an old command and a new noun (`block`: `mp block spam@x.com` was the command, `mp block add` is the noun's verb) cannot be refused on the command word alone; `renamed_command` in `src/main.rs` skips the options after it and decides on the next word.
- `cargo test --workspace` at full parallelism on the home server, beside other sessions' builds, can run rustc out of memory; build and test with `-j 4`.
- clap's `next_help_heading` on a flattened struct also applies to every flag declared after it in the parent, so a heading for a group of flags goes on each argument as `help_heading`.
- Matching calendar lines in an SMTP capture needs the quoted-printable soft breaks (`=` at a line end) and the iCalendar folding (a line break followed by a space) undone first, or a long `ATTENDEE` or `DESCRIPTION` line is split where the test looks for it.

## The TUI's cards: what the golden frames and the test helpers hide (2026-12-11, PERSO-429)

- A golden frame names a colour by the first theme slot whose value matches it, so changing a slot's value, or giving two slots one value, changes snapshots where nothing on screen moved.
- A padded card takes its height from `Paragraph::line_count` at its inner width, not from its number of lines: a line that wraps takes more rows than one.
- The root crate's `src/tui_tests` build their frames from the fixtures of `ui::golden_frames`, so a layout change moves snapshots in both suites. Run `cargo test -p mp-tui` and the root `tui_tests::` on every TUI change: the root suite once stopped compiling and hid stale snapshots.
- `cargo insta accept` needs `--workspace` from the root. A test with several snapshots stops at its first failing one, so accepting it takes a round per snapshot; `INSTA_FORCE_PASS=1 INSTA_UPDATE=new` writes the `.snap.new` of every failing snapshot in one run.
- Find a pill in a test with `golden_frames::row_text`, not `text_rows`, which does not map the pill caps. Snapshot text trims trailing spaces, so a blank last cell disappears (`src/tui_tests/availability.rs` pads its rows to 52), and a test that finds rows by border characters breaks on a panel without a border.
- The PNG renderer behind `scripts/tui-screenshot.sh` shows no dimming: judge an overlay in the screenshot by its edges.
- A fake `Queries` that panics on a method it does not expect makes `settle_preview` fail on its ten-second deadline ("the preview read never came back") instead of with the panic: the read runs off the test's thread, and its answer never comes.
- A render step that counts something as seen (a status message, an activity entry) must run after the overlays: an overlay panel clears a margin around itself, which on a short terminal takes the status row it was drawn on. `ui::render_status_line_and_overlays` compares the row's characters before and after the overlays.

## Editing config.toml in place, and a dependency the desktop crate cannot take (2026-12-11, PERSO-440)

- `toml_edit::DocumentMut`'s `Display` does not keep the file's bytes: it writes LF in a CRLF file, regroups interleaved dotted keys and drops an assigned key's line comment. An edit that must keep the file splices the value's span from `ImDocument` into the original text (`clients/tui/src/theme_key.rs`).
- A registry dependency added to mp-core, mp-client or mp-protocol must also resolve in `clients/desktop/src-tauri/Cargo.lock`, which has its own pins: `toml_edit` 0.22 in mp-core clashed with the desktop's `toml_datetime =0.6.3`. `tests/desktop_lockfile.rs` catches a missing entry, and `cargo metadata --locked --filter-platform aarch64-apple-darwin` in `clients/desktop/src-tauri` checks the resolution on the server.

## Removing a field from synced notes (2026-12-14, PERSO-443)

- A field a synced version's fingerprint hashes must stay in storage after it leaves the protocol: the Message-ID of every copy already on the server names the old fingerprint, so a machine that recomputes it without the field rejects those copies and never deletes them. The retired note preset stays in `notes.json` as `legacy_preset`, hashed and never shown, and setting the note again drops it.
- The daemon's `config.validate` (`validate_document`) must call every check `parse_global_config` runs, or the config editor accepts a file the reload refuses; removing one combined check (`validate_notes`, which also ran the `[agent]` checks) silently dropped the other.
- The fixture tests compare the `note.export` and `note.handoff` texts, and `phase5_parity_gate` wants a `_daemon` twin for every new golden frame.

## Typed address lines in a draft (2026-12-17, PERSO-425)

- gray_matter closes the frontmatter at the first later line whose `trim_end()` is `---`, so a closing fence may carry trailing blanks; any scan that rewrites frontmatter lines must use the same rule (`frontmatter_fences` does), else it reaches into the body. `set_draft_id`, `rewrite_draft_recipients` and `rewrite_frontmatter_scalars` still use the exact `---`.
- A rewrite that repairs invalid YAML runs only after YAML refuses the file as written, so a valid draft (a flow mapping included) keeps its meaning.

## A draft row has no `MessageRef` (2026-12-22)

- `EmailEntry::msg` is `None` for every draft, so code that names a row by it compiles, works in every other mailbox and silently does nothing in Drafts: the selection, the preview body and the cursor anchor each had this bug. Name a row by `EmailEntry::key()` (`EntryKey`), and test the Drafts list with `draft_entry` in `clients/tui/src/app/keys.rs`.

## A client call that times out may still run in the daemon (2026-12-25)

- The client that stopped waiting cannot tell a lost request from a slow one, so a second press runs the action twice. An action that must happen once (`event.create`, `send.invite`) carries a request id the client makes before its first attempt and keeps for every repeat.
- A record that holds something back until a later pass confirms it (a draft's noted absence) must be cleared wherever that later pass can be switched off; the test goes through the function the daemon calls (`reconcile_account`), since a check further inside is never reached.
