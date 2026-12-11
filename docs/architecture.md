# Architecture

How mailypoppins is put together.
Read this before non-trivial changes.

## Project invariants

- The server is truth, the store is a cache.
Received mail lives in a per-account SQLite file plus a content-addressed blob store, and both are disposable: a schema mismatch, a failed integrity check or an unreadable file is answered by deleting the store and letting the next sync refill it.
Nothing in the store may be the only copy of anything the user typed.
- Drafts are the only local truth.
They are Markdown files with YAML frontmatter under `<account_dir>/drafts/`, written by `mp draft new` and by `$EDITOR`, and the `drafts` table is a derived index over them.
Each draft is mirrored to the account's server Drafts folder (PERSO-139, `src/draft_mirror/`): the copy there is a rendering of the file, and a change made on the server reaches mp only by rewriting the file.
- What the user typed outside a draft lives in the data directory beside the stores, never in them: the blocked senders in `<data_dir>/blocked-senders.json` (PERSO-261) and the notes on mail in `<data_dir>/notes.json` (PERSO-315), each replaced atomically, private to the user, and read and written by the daemon alone.
A note is held by the account and `Message-ID` of the message it is on, or by the id of its draft, never by a mailbox, so it follows its message when it is archived and every copy carries it; a sent draft's note moves onto the `Message-ID` it went out with.
A note keeps a snapshot of the headers of the mail it is on, so it survives a rebuilt store; a note whose mail is gone from every mailbox is marked orphaned and stays until it is cleared, never deleted silently.
The notes cross to the other machine through a folder on each account's own server (PERSO-373, `src/notes_sync/`), merged into `notes.json` note by note at every sync; `notes.json` stays the copy every answer reads.
- Received mail is read-only locally.
The client never edits a message body; it changes flags and mailbox membership, and the server is told immediately.
- No migration paths until v1.0.
When changing data formats, secret storage or wire protocols, drop the old code and prompt the user to reconfigure.
Do not write v1 to v2 migrators.
- Every mailbox operation goes through the daemon.
The CLI, the TUI and the desktop app make the same daemon calls and offer the same capabilities; no client reaches the store, a server or a secret on its own.
The `CLI_ENGINE_RESIDUE` rows of `tests/architecture_boundaries.rs` are the open exceptions, each a follow-up in PERSO-223.
- The TUI implements no email logic.
No SMTP, IMAP, MIME or Graph REST code belongs in `tui/app/` or `tui/ui/`; the TUI layering section below states what those two layers do and do not touch today.
- Windows is targeted via WSL only.
No native-Windows code paths (registry, Credential Manager).

## Crate shape

A Cargo workspace: the root package is the library plus the binary, and `crates/mp-core`, `crates/mp-protocol`, `crates/mp-client` and `clients/tui` are the four crates beside it (see "Daemon and crate boundaries" below).
The engine lives in the root package's `src/lib.rs` modules, the shared engine-free modules in `mp-core` (re-exported from the root crate under their old paths), the terminal client in `mp-tui` (re-exported as `mailypoppins::tui`), and the daemon in `src/daemon/` drives the engine; the CLI and the TUI are clients of it over a Unix socket and spawn no `mp` subprocess for mail work, every mailbox operation being a daemon call (the CLI starts the daemon itself on demand).
The programs they do start are the user's own tools: `$EDITOR`, `zoxide`, the system opener and notifier, and, for the notes hand-off (PERSO-315), the coding agent.

| crate | what it owns | what it may link |
|---|---|---|
| `mailypoppins` (root) | the engine, the daemon, the CLI | everything |
| `crates/mp-core` | the engine-free shared modules | `mp-protocol` |
| `crates/mp-protocol` | the wire types, the framing, the fixtures | nothing of this workspace |
| `crates/mp-client` | the socket transport, the handshake, and the client kernel every client shares: the session thread, its event stream, the `Queries` door and the typed reads over it, the row deltas, the `StateTracker` watermark, the connect-subscribe-settle helper | `mp-protocol` |
| `clients/tui` | the terminal client: model, keys, views, the mapping of the typed reads onto its model, and the event application | `mp-core`, `mp-client`, `mp-protocol` |
| `clients/desktop` (`mp-desktop`) | the macOS GUI (#0129): a Tauri 2 Rust layer and a React frontend, in its own workspace outside this one ([README](../clients/desktop/README.md)) | `mp-core`, `mp-client`, `mp-protocol`, by path |
Config types derive `Clone` so they can be moved into background threads.

The installed binary is `mp` (`cargo install --path .`).
The Cargo package and library are `mailypoppins` (#0022), so imports read `use mailypoppins::...` and `insta` snapshot files are prefixed `mailypoppins__`.
The user-facing name and version string is `mailypoppins X.Y.Z`, set via clap `#[command(name = "mailypoppins")]` and `#[command(version)]` in `src/main.rs`; the Homebrew formula test asserts against that string.
The one place the old spelling survives is the keyring service fallback below.

## Daemon and crate boundaries

mp is built around a local daemon that owns every store read, every network call and every durable operation, and the CLI, the TUI and the desktop app (`clients/desktop`) are its clients ([native-gui.md](../.agents/plans/native-gui.md)).
The wire contract is [daemon-protocol.md](daemon-protocol.md) and the operator's half is [daemon-operations.md](daemon-operations.md).
What follows is the shape that design gives the tree.

### The shared crate

`crates/mp-core` owns what a client and the engine both need and neither owns: configuration and the data-directory layout, secrets and the OAuth2 token cache, signature files and `app_state`, RFC822 parsing, the reading form of a body (`body::for_reading`, PERSO-291), the shared types, iCalendar parsing and building, the search grammar, the `mp://` selector grammar, the draft file format, the editor a client hands a file to (`editor`, PERSO-320), the contact index, the iMIP reply fold, desktop notifications, `TimingSpan` and `SyncHealth`.
It reaches no store, no IMAP session, no outbox and no sending transport, which is the whole of its definition; P5-U10a (#0126) moved it out of the root package so that `clients/tui` has somewhere to depend on, and P5-U10b finished the closure.

Every module it holds is re-exported from `src/lib.rs` under the path it had inside the root package, so `crate::config::…` and `mailypoppins::parse::…` resolve unchanged everywhere: the CLI, the daemon, the TUI and the integration tests.
Six modules are split rather than moved whole, and in each case the root crate keeps the half that reads an engine and re-exports the rest with `pub use mp_core::<module>::*`:

| module | in `mp-core` | left in the root package |
|---|---|---|
| `selector` | the grammar, the parser, the formatter, percent-encoding, `draft_not_found` | `resolve_received` (one indexed lookup, `store::read::find_by_message_id`, asking the `Message-ID` with and without angle brackets), `resolve_draft` (one indexed lookup) and the `MessageRowRef` impl for `store::read::MessageRow` |
| `search` | the whole parser and its four renderers, plus `imap_query`, the three pure IMAP string helpers it reads out of `imap_client` | nothing; `imap_client::search` re-exports the three helpers |
| `invite` | the ICS building, `Rsvp`, the reply builder, the date and duration grammar | `plan_invite`, `InviteRequest`, `InvitePlan`, `GRAPH_REFUSAL` (they read an account) |
| `reconcile` | the fold: `InviteMessage`, `fold_replies`, `apply_replies`, `fold_status`, `own_rsvp`, `ReconcileReport` | `load_invites`, `event_for_message`, `reconcile_account` (each opens a store and reads blobs) |
| `contacts` | `cache`, `filter`, `matcher`, `rank`, `types`, `vcard` whole, plus `extractor`'s observation half (`observe`, `process_header`, `self_address`) | `build_index_for_account`, the store rebuild, and `hooks`, which reads `sync::FreshObservation` |
| `draft` | the file format: the skeleton, the signature sentinels, the frontmatter rewrites, the reply and forward builders, `validate_draft`, `preview_draft`, `find_drafts`, `mark_as_*` | `new_draft_skeleton` (mints an id), `source_from_row`, `create_draft_from_source`, `settle_sent_draft`, `delete_indexed_draft` |

`mp-core/addresses.rs` arrived the way `imap_query` did: four pure RFC 5322 string functions (`split_addresses`, `normalize_address_for_smtp`, `quote_display_name`, `format_recipient`) that lived in `send` because that is where the first caller was, and that `draft`'s validation reads without wanting a transport.
`send` re-exports the three public ones.

`#[cfg(test)]` does not cross a crate boundary, so the test seams the root crate's own tests depend on are behind a `test-support` feature on the crate that owns them, which the root crate enables through its `[dev-dependencies]` entry.
`mp-core`'s carries `config::test_env`'s thread-local data-dir overrides (#0077), the per-process sandbox home a thread without an override resolves under, so a `spawn_blocking` worker of a test never reaches the real home (PERSO-369), and `parse::test_temp_root`'s per-thread materialisation root, both under a run root `<tmp>/mailypoppins-tests/<pid>-<start nanos>` that a later run with the same pid never shares and prunes once nothing in it, the root or an entry directly under it, changed for a day (PERSO-410).
Every home lookup goes through `config::home_dir()` and every `~` a path names expands through `config::expand_tilde` (the config and data dirs, a signature path, an attachment path, the hook and agent working directories, the directory picker's `~/Downloads`; the service unit paths through `config::test_home()`), never `dirs::home_dir` or `shellexpand::tilde`, so it lands in the sandbox too (PERSO-410); the one exception is the parity oracle's build cache, which stays in the real home so every run shares it.
`mp-tui`'s feature carries the sessionless `App` constructor, the two preview primers, the preview-span counter, the golden-frame fixtures and `app::test_clock::PinnedNow`, which holds the Calendar view's `calendar_now()`, and the date-jump prompt's today with it, on one instant so a test and the view agree on today across midnight (PERSO-411), all of which `src/tui_tests/` builds on.
Resolver v2 keeps a dev-dependency's features out of a plain `cargo build`, so the shipped binary compiles exactly what `#[cfg(test)]` used to leave out.
`cargo test` and `cargo run --example` do turn the feature on for the `mp` binary and the examples they build, so every `fn main` calls `config::use_real_directories()` first: a no-op in a shipped build, and in a test build what keeps the `mp` an integration test starts with its own `HOME`, or a probe under `examples/`, out of the sandbox.

### The client-side crates

`crates/mp-protocol` owns the wire: the JSON-RPC message structs, the numeric error table, the newline framing codec and the event envelope.
It knows nothing about sockets, accounts or the store, and `crates/mp-protocol/fixtures/*.json` pins one committed example of every public shape.
It also owns the pure serde types both ends of the socket speak, which is why `mp_protocol::calendar` holds `EventFrontmatter` and `EventAttendee` (re-exported from `mailypoppins::types` under their old paths) beside `CalendarEvent`, the event `calendar.view` and `event.get` answer with.
The `state.bootstrap` snapshot is typed whole in `mp_protocol::state`, and its three projections reuse the types their other carriers decode with: `send::HoldStatus`, `operation::OperationStatus` and `diagnostic::HealthCheck`.
The daemon builds those three from the protocol types too (`OperationStatus::to_wire`, `Check::to_wire`), so the snapshot, `operation.status` and the events cannot render one shape two ways.

`crates/mp-client` owns the transport: one `Connection` is one Unix-socket connection, and the crate carries the `initialize` handshake and the typed errors a caller branches on.
It owns no policy, no paths and no configuration.
It also owns the client kernel lifted out of the TUI so the desktop client can share it, everything a client needs that is not rendering:

| module | what it holds |
|---|---|
| `session` | the session thread, `Session`, `QueryHandle`, the injected `Connector`, `call_within` and `DEFAULT_CALL_TIMEOUT` (30 s) |
| `events` | `Incoming`, `Subscription` |
| `queries` | the `Queries` trait and the typed reads over it in `mp_protocol` types: `list_messages` / `decode_message_rows` / `row_from_wire` (`MessageListRow`), `list_drafts` (`DraftListing`), `decode_search_hits` (`SearchHit`, the one result struct the protocol lacked), `mailbox_rows` (`MailboxRow`), `message_body`, `message_html` (`MessageHtml`, the inline browser rendition), `thread`, `message_invite`, `message_ics`, `draft_path`, `calendar_list`, `calendar_view` (`CalendarViewResult`), the resource parsers, and `MessageRowDelta` with an `apply_row_delta` over a held `Vec<MessageListRow>` |
| `state` | `StateTracker`, the watermark over one instance's revision stream: another instance is refused stickily, at-or-below is a duplicate, any jump above is applied (a coalesced stream skips numbers), and only `state.resync_required` poisons it |
| `operation` | the one-shot client's sequence on a `Connection`: `open` (connect and handshake under a budget), `subscribe_within` (`state.bootstrap`), `run_operation`, `settle`, `await_operation`, and `Settled` |
| `connection` | `Connection::call` and `call_within`, the per-call budget, with `ClientError::Timeout` and `ClientError::Closed`; a timed-out or abandoned call closes the connection, every later call answers `Closed`, and a long-lived client reopens |

`mp-client` links `mp-protocol` alone, not `mp-core`: the two reads that need `mp-core` (the Drafts branch of the listing, which needs `DRAFTS_MAILBOX`, and the draft body, which is `draft.path` plus `mp_core::draft::parse_email_draft`) stay in the TUI, because a string constant and one parse call do not earn the transport crate `mp-core`'s keyring, HTTP and TLS dependencies.
The policy stays with its owner: the socket path, the on-demand start and the exit-4 diagnostic are the binary's (`src/daemon/client.rs`), the per-method budgets are the CLI's (`DAEMON_TIMEOUT` and its two 300 s siblings in `src/main.rs`), and what a refused read looks like on screen is each client's.
`mp_tui` re-exports `session`, `events` and the `Queries` trait under their old paths.

`clients/tui` is the terminal client itself since P5-U10f (#0126): the model, the key handlers, the views, the typed reads, the command layer and the event application, re-exported from `src/lib.rs` as `mailypoppins::tui` so every old path still resolves.
It reaches a daemon through a `session::Connector` the binary hands it, two function pointers onto `daemon::client::{client_session, reopen_session}`, because the socket path, the on-demand start and the `MAILYPOPPINS_DAEMON_REQUIRE` bookkeeping are the binary's and this crate links neither the daemon nor the lifecycle.

None of the four depends on `mailypoppins`; that is the boundary that matters, and it is a resolver error rather than a guard's opinion: a GUI links `mp-client` alone, the TUI links three client crates, and neither can reach the engine by accident.
The daemon itself is not a crate; it is `src/daemon/` inside the root package, because it drives the engine that already lives there.

### The `daemon` feature, and its removal

For Phases 2 to 3b, `src/daemon/` sat behind `#[cfg(feature = "daemon")]` and every daemon contract test had an explicit `[[test]]` target in `Cargo.toml` with `required-features = ["daemon"]`.
Cargo skips building a target whose required features are unmet, which is what let a contract test land in one commit and its implementation in the next: the test commit's proof was that `cargo test` was green and unchanged while `cargo test --features daemon` failed to compile with unresolved imports naming exactly the contract items.

P4-U1 removed the feature.
From Phase 4 the daemon is required by default, so there is one build, one test command and no `[[test]]` stanzas at all (Cargo autodiscovers `tests/*.rs`):

```sh
cargo test --workspace   # the whole tree, daemon included
```

The help surface evolves past `docs/baselines/pre-daemon/cli-help.txt` since the cutover shipped (its README lists the post-cutover divergences), with `tests/cli_help_snapshot.rs` as the living pin: `mp daemon` and `mp account` are listed in `mp --help`, and only the `--daemon` flag of `mp account list` keeps `hide = true`.

`tests/test_selection_guard.rs` defends the arrangement from the other side.
It counts `#[test]` attributes by scanning `clients/tui/src/**/*.rs`, `src/tui_tests/**/*.rs` and `crates/mp-core/src/**/*.rs` rather than by asking the harness what it selected, so a workspace change that silently deselects a whole file of tests fails the guard instead of shrinking a summary line nobody reads.
The five floors are 302 TUI tests, 166 root-crate TUI tests, 416 `mp-core` tests, 20 golden-frame tests and 18 snapshot files, and they track the tree rather than the pre-workspace commit: a floor a hundred tests below the tree lets three whole test modules vanish together without failing.
The TUI floor came down twice, 492 -> 467 when P5-U10c-I2 moved the agenda loader and its 25 tests to `src/agenda.rs`, and 467 -> 302 when P5-U10e moved 165 more to `src/tui_tests/`, which is the second floor: 302 + 165 is 467, and neither move left the root package until P5-U10f moved the 302 with the crate.
The `mp-core` floor is #0126's and its arithmetic is the same proof: the root package's `--lib` run went from 1 398 to 982 across P5-U10a and P5-U10b while `mp-core` runs 416, and 982 + 416 is 1 398.

### What the daemon owns since Phase 6

Phase 6 (#0125) is the phase that makes the daemon something which can be left running, and it added five things to `src/daemon/` rather than to any client.

**The undo-send hold is a scheduler** (`src/daemon/hold.rs`).
A held send is an operation with a deadline: `send.draft` and `send.approved` answer `{operation_id, held: true}` at once, a task publishes one `send.hold_tick` a second, and at the deadline it awaits the very future the unheld path would have spawned, so there is one send path and not two.
The window is `email.send_hold_secs`, resolved by the daemon from the configuration it already owns, which is why `hold` is a boolean on the wire and why `mp draft send` bypasses the hold by passing nothing.
One hold ends exactly once because the table is the authority: `fire` and `cancel` both remove the row under one mutex, so the timer task needs no cancellation token.
The TUI only renders it; `u` is a round trip (`Action::CancelHeldSend`) and the countdown stays on screen until the daemon says it is cancelled.

**Shutdown is a sequence, and the order is the contract** (`src/daemon/shutdown.rs`).
Mark shutting down, cancel every armed hold, announce `daemon.shutting_down`, answer the `daemon.stop`, wait out the grace, stop the watchers and the runtimes, report `daemon.stopped` on the asking connection and close every connection, unlink the three runtime files.
Steps 1 to 4 run inside the connection task that answered, so the answer cannot describe a daemon that has already moved past them; steps 5 and 6 run in a driver task, because the grace may be ten seconds and the stop's answer may not wait for it.
The grace is a ceiling and never a sleep, which is what keeps stopping an idle daemon as cheap as every fixture in the test tree needs it to be.
`SIGTERM` and `SIGINT` run the same steps, so a unit stopped by systemd is as graceful as a typed `mp daemon stop`.

**Diagnostics are an assembly, not a family of getters** (`src/daemon/diagnostics.rs`).
One module holds the checks, the ledger a check's status is compared against, the log reader and the redacting bundle writer; everything else is routing, four method arms and three CLI commands.
A check is re-evaluated when an account runtime reports, when a `config.reload` happens or is refused, and every 60 seconds as a safety net, and only a status that *moved*, or a detail that moved under a `warn` or `fail`, publishes `diagnostic.check_changed`.
Reads evaluate and publish nothing, which is what keeps a bootstrap from announcing the very checks it is handing over in the same frame.

**The login service is two templates and a writer** (`src/daemon/service.rs`, `src/daemon/templates/`).
`mp daemon install-service` writes a systemd user unit or a launchd agent, both running `mp daemon run` by the absolute path `current_exe()` resolved to, and both carrying the two directory variables the installing `mp` resolved.
The templates are compiled in rather than `include_str!`ed from `tests/fixtures/service/`, so the library does not need its own test fixtures to build, and one module test asserts the two copies are byte-identical.

**The operation registry forgets** (`src/daemon/operations.rs`).
It kept every operation the process had ever started, which the soak measured at about 0.8 KiB per settled operation, never returned; a `start` that finds more than `HISTORY` (256) settled entries now forgets the oldest of them first.
Live operations are never forgotten, because the table is also what a disconnect and a shutdown cancel through, and an id past the window answers as an id this daemon never issued, which a client that outlived a restart already handles.

The operator's half of all five - the commands, their stdout, the environment hooks and the recovery paths - is [daemon-operations.md](daemon-operations.md).

### The engine-import allow-list, the engine-path allow-list, and the CLI's engine-touch residue

`tests/architecture_boundaries.rs` holds all three halves of the client/engine boundary.

The first walks `clients/tui/src/`, collects every `use` of an engine module, and asserts the set equals `tests/fixtures/tui-engine-imports.txt`.
The second (P5-U10d-T) is what the import scan could not see: most of the calls that blocked the crate move were spelled as fully-qualified paths no `use` line mentions, so the import list read six while the work was six *groups* of call sites.
It walks the same tree for those paths, over production code only, and asserts the set equals `tests/fixtures/tui-engine-paths.txt`.
Test modules are stripped, whole test files are stripped by deriving them from the `#[cfg(test)] mod x;` lines that declare them, and `use` lines are stripped so nothing is counted by both guards.

**Both fixtures are empty since P5-U10f**, and both scans are now a belt over the braces the manifest provides: `clients/tui/Cargo.toml` names `mp-core`, `mp-client` and `mp-protocol` and no `mailypoppins`, so an engine import does not resolve.
They are kept because a fixture that reached zero and was deleted would have to be written again from memory the day someone adds the dependency back, and because a row appearing names the file and the module where a hundred lines of resolver error would not.

`ENGINE_MODULES` is nine names rather than eleven: `secrets` and `oauth2` moved to `mp-core` in P5-U10a and were carried on the list unchanged for four units, which was untidy while the TUI could not link `mp-core` and wrong the moment it could.
They are covered instead by `the_tui_crate_reaches_no_engine_module_of_the_shared_crate`, which scans the whole TUI crate, tests included: the crate boundary cannot refuse those two, because `mp-tui` does depend on `mp-core`, and a client that opened a keyring or ran a device-code flow would compile.
That scan reads a `use` as a path rather than as text, through the same brace-group machinery the import allow-list uses, so the module segment is found wherever the group puts it and however deeply it nests; a line that is not a `use` is scanned for the fully-qualified `mp_core::secrets` / `mp_core::oauth2` instead.
Matching substrings alone was the defect the P5-U10 review found: `use mp_core::{config, secrets::SecretBackend};` is a reach no literal in the old four-entry list covered, and a braced group has no canonical order.

Both allow-lists are records, not ceilings: a removed import or a removed call fails the test as loudly as a new one, because the counts were the migration's progress bar.
Re-record a deliberate change with `UPDATE_TUI_ENGINE_IMPORTS=1 cargo test --test architecture_boundaries`, which rewrites both fixtures.
Neither is feature-gated and both pass on the pre-daemon tree, and `engine_imports` takes the client source root as an argument, which is what let P5-U10f re-point it at `clients/tui/src` without a rewrite.

The third (P4-U15) walks the client-side sources - `src/main.rs`, the `src/*_cmd.rs` handlers, `src/cutover.rs`, `src/config_cmd/` - for the 23 symbols that open a store, a secret backend, a network backend or an engine lock, and compares the result against `CLI_ENGINE_RESIDUE`, an inline table whose third column is why each survivor is still there.
Three rows in one group, the startup preamble, which runs before any socket and on the no-daemon list too.
The server leg of `mp mail search` (`docs/parity-matrix.md` LST-06) left with PERSO-175, when `mp mail search` became a client of `message.search_server`; `mp config show`'s secret and token probes when it became a client of `account.credentials`, and the two setup wizards when they became clients of `config.probe`, `config.oauth2_login`, `config.init`, `config.add_account` and `config.set_password` (the daemon leftovers, 2026-10-22).
The TUI is outside this list because it is outside this crate: `clients/tui` cannot reach any of the 23 symbols, which is what the first two halves record.
There is no `UPDATE_` switch for it: an entry is added by hand, with its reason, or it is not added.

`docs/baselines/phase4-gate-evidence.md` is the long form.

### The daemon CLI surfaces

`mp daemon` and `mp account` are listed in `mp --help`; only the debug `--daemon` flag of `mp account list` carries `hide = true`, which `tests/daemon_read_only_methods.rs` asserts.

- `mp daemon run | start | status | stop | restart`, the lifecycle commands, plus `install-service | uninstall-service` (the login units) and `health | logs | support-bundle` (the diagnostics), all added in Phase 6 under the same subtree.
- `mp account list --daemon`, a hidden flag that asks the daemon's `account.list` instead of answering in process, scoped to the one command that has an in-process answer to compare against.
  It never falls back; with no daemon to reach it exits 4.
- `mp account list`, which lands with the daemon work because it is the oracle `mp account list --daemon` must match.

## The store

One `store.sqlite3` per account, in the account directory, opened in WAL mode with a 5 s busy timeout and `synchronous = NORMAL` (`src/store/mod.rs`).

The drop-and-rebuild contract is the reason there is no migrator.
`Store::open` rebuilds the file from scratch when the stamped schema version is not the current one, when a required table is missing, when `PRAGMA integrity_check` fails, or when the file does not open as a database at all.
None of those is a user-visible error: the store holds no truth, so the answer is a log line and a file built from scratch.
The integrity check walks the whole file, so it runs once per file per process rather than on every open.

One table is not a cache and does not go with the file: `outbox` (#0066, `src/store/rebuild.rs`).
Before the old file is deleted its unfinished rows (`pending_send`, `sent_pending_append`, `failed`) are read back defensively, by column name, so an outbox of an older shape still comes across, and are written into the new file with a reference on the raw RFC822 blob each one points at.
`done` rows owe nothing and stay behind.
The Graph server cleanups `mp outbox discard` leaves (`graph_cleanups`, #0063) are carried too, since each names drafts on the server nothing else does.
A row that cannot be carried, because its bytes are gone from the blob store or its columns are unreadable, is named in a `store-rebuild-<timestamp>.txt` note written next to the store; nothing about a submitted message is discarded silently.
The same pass then sweeps the blob tree, deleting every file the rebuilt store holds no refcount row for, so a rebuild cannot leave the blob directory full of orphans that nothing reclaims.

Schema v8 lives in `src/store/schema.rs`, which carries the identity notes in full; the short version:

- `messages` is one row per message per mailbox, with a synthetic `id` and `UNIQUE (account, mailbox, uid)` as the real identity.
The same message in two mailboxes is two rows.
Its `flags` column holds the IMAP flag string, which is where the second status axis lives (#TKT-0051): `\Seen`, `\Answered` and the `$Forwarded` keyword, parsed into `types::MessageFlags`.
Three independent bits rather than one state, and no schema change, because the column was already there and every sync pass restates it for the whole window.
The `messages_message_id` index is deliberately non-unique: it serves threading, idempotent re-ingest, cross-mailbox copy detection and selector resolution.
`thread_id` and the additive `conversation_id` column are the conversation key and the second threading signal, the server's own conversation id on a Graph or a Gmail account ([Threading](#threading)).
- `blobs` is the refcount index for the content-addressed blob store, and `message_blobs` is the per-message list of `body`, `html`, `raw` and `attachment` references.
Refcounts live in the database so a reference can be taken in the same transaction as the row that carries the hash.
An `attachment` reference also carries the additive `content_id` and `is_inline` columns ([Inline images](#inline-images)).
- `messages_fts` and `messages_fts_tri` are two contentless FTS5 indexes (`content=''`, `contentless_delete=1`) over subject, from and body text (`store::fts`).
`messages_fts` uses the default `unicode61` tokenizer and holds whole words, so it answers a word, a word prefix and a phrase; `messages_fts_tri` uses `trigram case_sensitive 0 remove_diacritics 1` and holds every run of three characters, so it answers a substring of three characters or more anywhere in a word, whatever the case (PERSO-276).
The trigram index costs about fifteen times the word index: on the TUM store of 2 250 messages it is 60 MB beside 4 MB, the file grew from 10 to 79 MB, and a query still takes milliseconds.
Only `rowid`-returning `MATCH` queries work; there is nothing to rebuild from, and nothing needs to be, because a store that loses its index is dropped.
Both are written inside the same transaction as the `messages` row they describe and removed by every delete path (`fts::index`, `fts::unindex`), so they need no reconcile pass; `store::search::index_drift` is the check that says so rather than the comment claiming it.
`messages_fts_tri` is an additive table, so a store an older build wrote gains it empty with no version bump and no resync; the daemon's `runtime::fts_backfill` task fills it from `messages` and the body blobs, one short write transaction of at most 200 rows or 512 KB of text at a time with a pause between, resuming from a `meta` cursor after a restart, until the batch that stamps `meta.fts_trigram_complete` (a fresh store is stamped at creation).
A body the retention sweep evicted before its row was backfilled leaves that row in the trigram index by its subject and sender only; the word index keeps its entry, so its body stays findable by whole word, not by substring.
`store::search` is the query side (#0043), behind `mp mail search --local` and `message.search`.
Since #0086a it no longer parses: it lowers the shared query AST (`crate::search`) with `to_fts`, so `--local` and server search read one grammar and the #0043 two-grammar debt is closed.
Once `fts_trigram_complete` is stamped it lowers with `to_fts_substring` instead: a single word of three characters or more goes to both indexes as an either-clause (`FtsEither`), the trigram substring or the word index's rendering of the term as `to_fts` gave it, a shorter one matches word beginnings in the word index (a trigram index cannot match it), and a phrase of several words stays a word-index phrase; until then the search answers whole words from the word index, as it did before the trigram index existed.
The word side is a floor: the substring search never finds less than the word search did, so `don't` still finds "don’t" with a typographic apostrophe and `follow-up` still finds "follow up" through the word-index phrase the literal substring misses, and a row whose body was evicted before the backfill is still found by a whole body word.
A query is one statement: every `MATCH` is an arm of one `UNION ALL` tagged with its clause, the word-only terms one word-index arm and each either-clause a word arm and a trigram arm under one tag, and the union grouped by row keeps the rows every clause matched (`HAVING COUNT(DISTINCT clause)`) as one materialised set joined to `messages` once, so every `MATCH` runs once (joined as a second FTS table, an index re-ran its `MATCH` per row, 1.4 s against 17 ms).
One set rather than one per clause is what lets a pasted paragraph through: SQLite caps a join at 64 tables, and the arms are chunked as subqueries of 250 because it also caps a compound `SELECT` at 500 terms.
The rank is the sum of the arms' scores, an either-clause scoring the word bm25 plus the trigram bm25 of whichever side matched, so a row matching on both sides gets both added, which tends to rank a whole-word hit above a mid-word one without guaranteeing it: the trigram index counts every three-character run as a token, so its scores sit on another scale and compare only among the hits of one query.
- `sync_cursors` is keyed by `(account, mailbox)` and keeps `last_uid` (where the IMAP pull resumes) apart from `highest_modseq` (the CONDSTORE sequence a `CHANGEDSINCE` resumes from, #0041, with `modseq_from_uid` beside it: the lowest UID that sequence vouches for, so a capped pass can record one, PERSO-202) and `deltalink` (the Graph `/messages/delta` resume point, #0042; on a Graph account `uidvalidity` holds the hashed folder id that token is bound to, which is the analogous column on purpose).
The two were one column until #0054, which stored a UID where a modseq was read back.
`arrival_mark` (v5, #0072) is the one column here a later pass reads back: the UID above which the mailbox still owes the store a message the server lists, which keeps the prune gate shut until a pass reaches through it.
A message the pass downloaded and then failed to write pulls that mark under itself (v6, #0074), because a message not written is as absent as one never fetched.
- `ingest_failures` (v6, #0074) counts those failures per `(account, mailbox, uid)` and bounds them: after `ingest::MAX_INGEST_ATTEMPTS` passes the UID is given up on loudly and stops holding the mark down, so a message the store rejects deterministically cannot suspend the prune for the whole account for good.
A successful ingest deletes the row, so transient failures never accumulate towards the bound.
Its additive `was_arrival` (PERSO-335) is whether the message was new mail by the rule of the pass that first failed to bring it in (`sync::NewMail`), written with the row and never again: the pass that writes the message takes the answer with the row it deletes and announces the message, which the rule reads as old by then.
`NULL` is a row a build before the column wrote, or a message the rule could not judge, and announces nothing; a rebuild drops the table with every cursor and every message, and the first sync of a store announces nothing either, so the column needed no schema bump.
- `outbox` carries the durable send state machine described below.
- `drafts` is the derived index over the drafts directory. The daemon watches that directory itself instead of reading the index (`src/daemon/watch.rs`): a debounced one-second `stat` poll that reparses what settled and takes no engine lock.
- `draft_sync` (#0143, `src/store/draft_sync.rs`) says where each mirrored draft's server copy is: one row per `(account, draft_id)` with the folder, the copy's UID and the folder's UIDVALIDITY, the copy's `Message-ID`, and the time and the file hash of the last convergence. It is a cache table created additively at open (a table an earlier build created gains `message_id` and `claiming` the same way), dropped by a rebuild like `pending_ops`, and re-derived by the reconcile from the copy the draft's `server_message_id` names and the file. The row's `Message-ID` is what puts back a `server_message_id` a rewrite of the file dropped, before the push, the reconcile or a send reads the draft (PERSO-192). On a Graph account the folder is `drafts`, the UIDVALIDITY 1 and the UID a key of `graph_draft_versions` (PERSO-182, `src/store/graph_draft_versions.rs`), the cache table that names each `(immutable id, changeKey)` of a Graph draft with a key minted in increasing order; it goes with `draft_sync` in a rebuild, and a listing forgets the versions it no longer shows.
- `pending_ops` carries the durable mutation queue (#0039), and the drafts mirror's `push_draft` and `delete_draft` ops (#0143), which name a draft or a `Message-ID` rather than a `messages` row and roll nothing back: one row per owed server op, with `kind`, the `messages` row id in `target_message_id`, the full `ServerOp` plus its rollback and the `Message-ID` that row held in the JSON `payload`, and a `queued` / `settling` / `failed` state. `src/pending_ops.rs` owns it, the mutation twin of `outbox`. Like `outbox` its live paths are not the schema's concern, but unlike `outbox` it is a plain cache table: a lost queue row loses a flag change or delays a move, never a message, so it is dropped and rebuilt with the file.
- Every table carries `account`, although one file holds one account.
The redundancy keeps a future shared database a schema change rather than a rewrite of every query.

The blob store (`src/store/blobs.rs`) is `<account_dir>/blobs/ab/cd/<sha256>`: every raw message, decoded body and attachment is a file named by the hex SHA-256 of its own bytes.
The name is the content, which buys dedup, verification (a read re-hashes and refuses bytes that no longer match their name) and immutability.
Blob files are written before the transaction that references them, never inside it: an unreferenced blob is a harmless orphan a sweep reclaims, while a row pointing at a missing blob is a hole in the read path.

### Retention sweep

`src/store/sweep.rs` is the one code path that deletes user data (#0060), and it deletes only from the cache: blob *files* and their `blobs` refcount rows, never a `messages` row, so the listing stays complete and an evicted body comes back when its message is opened.
It runs after every `mp sync` and on demand via `mp util gc`, honouring the resolved `RetentionPolicy` (`max_disk_bytes`, default 10 GB, and the body/attachment age horizons).
A two-strike rule protects a store that briefly spikes: the first over-cap sweep only warns and persists a store-level marker in `meta`, the next over-cap sweep evicts, and dropping back under the cap clears the marker.
When it does evict, victims are taken age-horizon-first (attachments then bodies past their horizon), then attachment blobs oldest-first, then body blobs oldest-first, stopping the moment the store is back under the cap; a blob's age is its freshest referencing message, so a shared blob survives while any message still inside its horizon references it.
The sweep and a concurrent ingest cannot interleave mid-statement: both go through the store's single-writer WAL connection discipline, so a `mp util gc` run during a sync only ever sees committed blobs.
`message.get` brings an evicted body back on open (PERSO-205, `src/daemon/methods/message_body.rs`): from the raw message an IMAP row keeps or the HTML a Graph row keeps, neither of which the sweep evicts, else from the server for that one message, and stores it again when it hashes to the row's own `body_blob`.
The server leg runs on a task of its own and never holds the answer: `message.get` says `body_pending` at once, `message.body_fetched` tells the clients when the fetch is over, and the outcome is remembered for a minute, so a cursor moving offline asks the server once per message; only `mp mail show` waits for the body (`wait_for_body`).
At most two of one account's body downloads run at once, since Graph throttles a mailbox above about four concurrent requests and a throttled fetch would be remembered as unavailable; the others wait their turn and their rows answer `body_pending` meanwhile.
A plain `mp sync` still skips a UID it already has a row for, so only the messages a user opens come back and a store held at its cap does not download again what it evicted.
`mp util gc` still refuses to reclaim more than half a store at once without `--force`.

`sweep_pinned` is the same sweep with a set of blob hashes held back from the eviction plan, and the daemon fills it from the handles a client has materialised and not yet released (`ANO-6`, [daemon-protocol.md](daemon-protocol.md#materialised-handles)).
A pin changes who may be a victim and nothing else: the store's size, the two-strike marker and the half-store guard are all computed as before, over the plan the pin left, so `--force` still overrules the guard and never the pin.
`sweep` is `sweep_pinned` with an empty set, which is what `mp util gc` and the post-sync sweep call.

## Data flow

### Receive

A sync backend hands raw messages to `src/ingest.rs`, the only writer on the receive path.
One transaction per message writes the `messages` row, its blob references and its FTS entry, so a crash leaves whole messages behind and never half of one.
Re-ingesting a UID is an UPSERT that keeps the row `id`, its thread assignment and the blob references whose content did not change.
After a UIDVALIDITY reset, and when a locally moved row waiting on its `-id` sentinel reaches its destination, the row is found by Message-ID and rebound to the new UID in place (`uid_rebound`).
The sync engine ingests through `ingest::ingest_listed`, which refuses to write a listed UID as a new row when it may be the copy a local move or delete is taking out of the mailbox, with a server half that may not have landed when the listing was taken (PERSO-240): the op's own copy UID when it names one (`ops::ServerCopy`), any copy of its Message-ID when its row was still on the move sentinel.
When a complete listing no longer holds the op's UID (another client moved the message out and back), the copy under its Message-ID is withheld too unless a copy a twin row stands for (`ServerCopy::siblings`) is listed beside it, which is the rule `imap_client::ops::resolve_copy` applies to the same folder when the server half runs (PERSO-246).
The pass opens a `sync::departures::Watch` before it reads its skip lists: it holds the moves and deletes still `queued` or `settling` then, and journals every one `apply_move` and `apply_delete` commit while it is open, inside their transaction, because such an op may retire (delete its row) before ingest asks.
A refused copy is no ingest failure and holds no prune back; a copy still listed after the departure landed is a second one, and the next pass ingests it.
A Graph pass runs on the same engine (PERSO-213), so it ingests through the same `ingest_listed` under the same watch (PERSO-245); a message it hands over parsed carries its Graph item id, the watch is asked by that id (`Watch::departed_item`), and a pass that withheld an item records no delta link, since the link would claim the store held the whole folder.
Each Graph listing also writes the Graph id of every listed item onto the folder's row of that Message-ID (`messages.graph_id`, `ingest::bind_graph_ids`): Graph's default id, the one the listings return, which changes when the item moves, so every listing writes it again and a local move clears it.
A message with no `Message-ID` header gets a deterministic `sha256-<hex16>@local.invalid` synthetic id.

### Threading

Ingest gives a new row its `thread_id` (`resolve_thread_id` in `src/ingest.rs`), and an existing row keeps the one it has unless a later copy of its message or a parent that arrives after it moves it (below).
The headers are the primary signal: the thread of the nearest ancestor that `In-Reply-To` and then `References` (last entry first) name and the account holds.
An IMAP row reads them from its raw bytes; a Graph row has none, so its download asks for the two MAPI properties behind them and for the message's `conversationId`, and hands them to ingest as `ingest::ThreadHints` (PERSO-147).
The headers come first so one conversation threads the same whatever backend brought each message: a Graph inbox copy, an IMAP copy of the same mail elsewhere and the outbox's own Sent row agree on `Message-ID`s, and only the rows of a Graph or a Gmail account carry a server conversation id.
The secondary signal is `messages.conversation_id`: when the headers name nothing stored, the row joins the thread of the oldest row of its account sharing its conversation.
With neither, the row roots a thread at its own `Message-ID`.
A message is stored once per folder that lists it, and a copy stored before the parent its headers name follows the conversation or roots its own thread; once the new row is written, `gather_into_thread` moves the stored rows its headers link to it into its thread, on a Graph account as on IMAP (PERSO-363), so the folder a pass reaches first does not decide the thread.
A copy that followed the headers takes along its earlier copies whose `In-Reply-To` agrees with its own or is unknown, and the first copy of a message, or one that followed the headers, gathers the stored rows whose `In-Reply-To` names it and their replies in turn (the `messages_in_reply_to` index); this is what threads a parent stored after its reply when no conversation links them.
Only those rows move, never the rest of the thread they sat in: a row that shares the reply's conversation and no header link stays where it is.
A copy whose `In-Reply-To` names another parent means its `Message-ID` was reused by another message, so it stays, and so do the replies naming that `Message-ID`, which could answer either.
A reply linked to its parent by `References` alone is not gathered by a parent stored after it.

An IMAP server that offers `X-GM-EXT-1` is Gmail, and its rows carry Gmail's thread id as their conversation (PERSO-211).
Every fetch that brings a whole message into `messages` asks such a server for `X-GM-THRID` beside `BODY.PEEK[]` (`whole_message_items` in `src/imap_client/fetch.rs`): the sync download, the fetch by Message-ID behind `message.fetch` and the fetch that restores the row of a refused delete.
Two fetches that ingest nothing share the command and drop the id: the server search's second pass, whose hit is ingested only by `message.fetch`, and the fetch of the server's copy for a `.eml` export or a forward as attachment (`fetch_raw` in `src/daemon/methods/message_eml.rs`, through `fetch_raw_by_message_id`), whose bytes go into a file or a draft.
The draft mirror's fetch of a draft's bytes (`src/draft_mirror/folder.rs`) asks for none: a draft is a file and no row of `messages`.
The id is read off the `FETCH` that carries the bytes, so a flag update the server puts in the same answer unasked (RFC 3501 7.4.2) is neither the message nor a statement about its thread.
`async-imap`'s `Fetch` has no accessor for the attribute, so it is read where the repository reads its own FETCH answers, `FetchResponse::gmail_thread` in `src/imap_client/checked.rs`, from `imap-proto`'s `AttributeValue::GmailThrId`.
The id travels beside the bytes as `FetchedMessage::conversation_id` and reaches ingest as a `ThreadHints` holding nothing else, the headers still coming from the bytes.
A server that does not offer the extension is sent the commands it was sent before and its rows keep a `NULL` conversation.
Gmail lists one message in several folders, All Mail beside the Inbox or Sent, and each listing is a row of its own with the same thread id.
The listings of a message land in one thread whichever folder a pass reaches first, a message whose headers name a parent Gmail files in another thread included.

Whether a server is Gmail is what its own post-LOGIN `CAPABILITY` said.
The session pool reads it once per connection, keeps it on the session (`ImapStream::offers_gmail`) and records the last answer per server and user; a session opened outside the pool sends no `CAPABILITY` and takes that record, which is `false` until a pooled connection has reported, so no server is sent a Gmail fetch item before it has offered the extension.
A row fetched in that gap, a `message.fetch` before the account's first pass of a daemon run, keeps a `NULL` conversation and the re-thread of the next pass over its mailbox gives it one.
The server search renders `X-GM-RAW` by the same record (`imap_client::is_gmail`), with the host name (`imap.gmail.com`, a subdomain of `gmail.com`, a `googlemail.com` name) standing in until a pooled connection has reported.

`conversation_id` is an additive column: `NULL` means nobody asked the server (a row of an IMAP server that is not Gmail, an outbox row, or a Graph or Gmail row an older build stored), the empty string means the server was asked and named none.
For Gmail that is the defensive case, since Google's documentation shows a thread id on every message: a whole message answered without the attribute, or a UID the re-thread got no thread id for.
Graph's `conversationId` is stored as Graph spells it and Gmail's thread id in decimal; the lookup is within one account, so the two never meet.
The Graph sync re-threads the `NULL` rows that have no raw message once (`GraphClient::rethread_stored`, then `ingest::rethread_rows`): it walks the folder listing with the two properties and `conversationId`, about 500 bytes per message and no body, writes the signals, resolves each row as ingest would, and moves the row's whole old thread into the new one, so a reply re-threaded before its parent lands where a parent re-threaded first would have put it.
A row the complete listing does not name gets the empty string, so the candidates only shrink.
The IMAP sync does the same for a Gmail mailbox once its pass has closed it (`ImapBackend::finish_target`, `rethread_stored` in `src/imap_client/store_sync.rs`): the `NULL` rows on a server UID (`ingest::rethread_candidates_by_uid`) are asked with `UID FETCH <their UIDs> (UID X-GM-THRID)`, 1,000 rows a command and no header or body, under the UIDVALIDITY the pass listed, on a connection that offered the extension itself, and go through the same re-thread, their ids keyed by row (`ingest::rethread_rows_by_id`) since two copies of one `Message-ID` in a mailbox may sit in two Gmail threads.
Only a `FETCH` that carries the attribute is an answer: Gmail puts flag updates nobody asked for into the answer to this command.
A row no `FETCH` gave a thread id for is settled with the empty string, so it is not asked about on every pass: its UID is one the server holds no more, one it holds and names no thread for, or one the mailbox's current numbering never gave the row's message, which is what a pass over a renumbered mailbox leaves below the window it downloads.
A pass the user stopped asks nothing and leaves the rows to the next one.
A download does not thread a row that keeps its thread, so it leaves the row to the re-thread of its own pass: an ingest handed the raw bytes beside a thread id, of a row that has a thread, leaves a `NULL` conversation standing and turns an empty string back into `NULL` when the id it brings is not empty.
A row an older build stored therefore still reaches a re-thread that asks about it by a UID naming its message, after a renumbered mailbox's download, after the binding of a row parked on the move sentinel or filed under a placeholder UID (which is left out of the candidates until it sits on a server UID), and after a settle on a stale UID, once its message is downloaded.
A download that brings an empty id or none leaves an empty string as it is, so each further question costs one download of the row's message first and a row is not asked about pass after pass.
The rule is on what the ingest was handed, not on the row: every ingest that brings a Graph `conversationId` is handed no raw bytes and writes the id as before, and the one ingest of a Graph account that has bytes, the outbox's Sent copy, brings no id.

### Inline images

An inline image is an attachment whose `Content-ID` the HTML body references by `cid:` URL and whose bytes or file name say it is an image (`parse::is_inline_image`); an Outlook signature's `image001.png` is the common case (PERSO-165, #0145).
Ingest marks every `attachment` reference with the part's normalised `content_id` and that verdict in `is_inline`, for both backends: an IMAP part brings its `Content-ID` header, a Graph file attachment its `contentId`.
The id alone is not enough, because Exchange gives every attachment one, a PDF included, and a `cid:` link to a document stays a listed attachment.
The readers read the mark, and an inline image stays reachable: `read::attachments_for` lists every reference with an `inline` flag (`AttachmentRow::inline`, `inline` in `message.get`'s attachment list and in the hook payload), and the position in that full list, in stored order, is the `part` `message.materialise_attachment` takes, so it does not move when the backfill classifies a row.
`message.attachments` answers that list in reading order, the real attachments and then the inline images, with the `part` on every entry (PERSO-222), so a client shows the daemon's order and never derives an index.
`mp mail show` prints the real attachments, then an `Inline images:` group; the TUI picker and the desktop list put the inline ones after the real ones with an `inline` tag; `mp attachment save` writes both groups, and `mp attachment open` opens the inline ones only when the message has nothing else (a phone photo).
The forward leaves inline references out, and `messages.has_attachments` counts real attachments only, so a message whose parts are all inline images shows no paperclip.
On Graph the paperclip also keeps the server's own `hasAttachments` (`FetchedEmail::server_has_attachments`): it is false for an inline-only message, so a true one names a real attachment even when that is an attached Outlook item or a cloud link the store never holds, beside a stored logo; the metadata backfill reads the same fact from a non-file entry in the listing.
The browser rendition (`message.html` and `message.materialise_html`, `html_rendition` in the daemon) inlines `cid:` images as `data:` URIs from the stored blobs by `content_id` (`read::inline_references` and `read::inline_images_of`), which is what makes them show on a Graph row, which has no raw message; the desktop reader loads that rendition and needs nothing of its own.

`is_inline` `NULL` is a reference an older build stored, which the readers serve as before: listed, with the raw message re-parsed for the forward and the render where there is one.
The backfill writes the marks in bounded batches per sync pass: `ingest::classify_inline_from_raw` re-parses the raw of rows that have one (every IMAP row, and the outbox's Sent copies), and on a Graph account `GraphClient::classify_stored_inline` asks for each row's attachment list as names and content ids only (`$select=...,microsoft.graph.fileAttachment/contentId`, about 1.3 KB a message) and pairs it with the stored references by name in order.
Graph inline-only messages stored before 88342da1 have no attachment reference at all, because Graph's `hasAttachments` is false for them; `ingest::mark_inline_only_rows` queues those whose HTML references `cid:` for the attachment repair once per store, which downloads their images.

### Read

Everything the TUI, `mp util dump-mailbox` and the contact index show comes from `src/store/read.rs` and `src/store/drafts.rs`.
There is no directory-walk fallback: nothing writes `.md` for received mail, so a missing row is a bug in ingest and a walk that quietly produced the message anyway would hide it.
Attachments are blobs, so anything that needs a file materialises them: `mp attachment open` and the TUI's `o` into a handle directory under `<data_dir>/runtime/handles/`, one per handle, minted by the daemon and pinning the blob against the retention sweep for its lifetime (P5-U6, #0122), a forward draft into `<account_dir>/attachments/<message-id>/` so the draft keeps resolving them after the source row is archived or evicted.

### Mutate

A flag, move, archive or delete is one local write plus one server op, and both frontends now route it through the durable queue `src/pending_ops.rs` (#0039).
`apply_move` / `apply_delete` / `apply_set_read` / `apply_set_flagged` commit the local write and the owed `ServerOp` (defined in `src/ops.rs`, the library home of the remote op) in one transaction, so a crash between the halves can never lose the op nor leave the store optimistically changed with nothing owed.
`src/mutations.rs`'s `queue_*` functions call those `apply_*` and return the rows they touched for the list update; they moved out of the TUI in P5-U6, so the daemon's five message mutations and the TUI that asks for them run one pairing rather than two copies of one, and neither keeps a server thread or a rollback of its own, because the queue owns both.
The background `drain` retires confirmed ops and rolls failed ones back under the engine lock, and it runs at the sync/fetch resume points beside `resume_outbox` (`pending_ops::resume_account`), draining nothing and building no backend when no row is owed.
A `settle: false` mutation also asks its account's runtime for a drain (`AccountRuntime::request_drain`), and the runtime's drainer (`src/daemon/runtime/drainer.rs`, #0133) runs `resume_outbox` and then `resume_account` once that account's requests have been quiet for `DRAIN_DEBOUNCE` (1.5 s), without a sync: before it, only a tick drained the queue, and nothing scheduled a tick after a local mutation, so an archive stayed local until a manual sync or unrelated new mail.
The drain and a tick hold the same runtime turn, so a drain requested during a tick waits for it and then drains what arrived after the tick's tail read the queue.
A drainer drains once when it starts, which catches rows queued while no runtime was there to ask, and a mutation drain refused the engine gate by a pass outside the turn (the post-send outbox drain, a guarded `mp sync --mailbox`) reports `Resume::Busy` and is retried with a doubling backoff, six times at most.
A drain that rolled ops back publishes `mutations.rolled_back` rather than a `sync.completed`, and every drain that ran publishes the mailbox counts that moved.
Replay is exactly-once for the local half because the drain runs only the server op and never re-applies the local change, and it converges a crash-replayed not-found rather than failing it.
The CLI (`mp mail archive`, `mp mail move`, `mp mail delete`) enqueues through the same `apply_*` and then runs the op synchronously with `pending_ops::run_and_settle`, keeping its blocking UX: a success retires the row, a refusal rolls the local half back and returns the error.
That op is committed `settling` rather than `queued` (`Runner::Caller`), under a `SettleScope` the daemon opens before the commit and drops after the settle, so a sync tick draining the account while the op is on the server never runs it a second time (PERSO-236); the settle takes no engine turn, which would refuse the very tick its own change wakes.
A `queued` row on a message that has an older `settling` row (same `target_message_id`, the `messages` row id a move keeps) waits for it, counted as still open with no attempt spent, so the ops on one message still run in the order they were committed; once the settle ends, the daemon asks the account's drainer for a drain when anything is queued.
An older `queued` row the drain leaves owed holds the later ones on its message back the same way (PERSO-243): one whose backoff has not elapsed, one the server just refused short of `MAX_ATTEMPTS`, or one that waits itself; the drain works oldest first, so an older op that runs releases the ops behind it in the same pass, and a held op starts its own backoff and budget only once it is first in line.
When the older op is a move refused for good, the later ops still owed on its message, `queued` or `settling`, are rolled back with it and parked `failed` unrun (`refuse`), newest first and before the refused op's own rollback: each was committed against the folder that rollback takes the message out of (a star names the folder the refused move put the message in), and each move's rollback restores a whole snapshot (a mailbox and UID), so only the reverse order lands the message where the server still has it.
The caller's settle does the same when the server refuses its move, or when it gives up waiting and discards its move unrun: a star queued behind the settle names the folder the move was taking the message to.
It names the ops it parked on its error (`pending_ops::LaterOpsUndone`), and the daemon announces their number as `mutations.rolled_back`, as the drain counts them among its failed ops: a star a `settle: false` client queued would otherwise be undone with no client told (PERSO-243).
Any other op refused for good (a flag toggle, a delete, a post-send flag) changes no folder, so the later ops stand as committed and run in order once it is parked.
A refused flag toggle puts back only the bit its op changed, from the flag string its rollback carries (`roll_flag_back`), so a `\Answered` a reply wrote meanwhile survives; when a later toggle of the same flag is still owed, the local bit is that toggle's and is left alone, and that toggle's rollback is pointed at the value from before the refused one, which is what the server keeps.
The listing of the later ops, every rollback and the refused row's own settle are one immediate transaction (PERSO-249): a daemon command on another connection commits its op in an immediate transaction too, so it lands before the refusal, where the listing finds it, or after its rollbacks, never in between against the moved state that nothing would roll back.
A command reads the row it addresses before that commit, outside the transaction, so a refusal can roll the message back to another folder in between: each `mutations::queue_*` names the store mailbox it read the row in (`mutations::Mailbox`), and the `apply_*` behind it checks inside its immediate transaction that the row still stands where that read found it, in the same mailbox under the same Message-ID (`pending_ops::Target::At`), so an op addressed to the folder a refusal took the message out of is skipped with a log line rather than committed against it.
A sync that only gives the row a new UID in that mailbox (binding the placeholder of a move, unbinding a squatter) leaves the op standing, since its server half finds the copy by Message-ID when the UID it names no longer holds it (`imap_client::ops::resolve_copy`).
A delete orders nothing after it (`orders_later_ops`): it removes its row, and `messages.id` has no `AUTOINCREMENT`, so an op committed after it with the same `target_message_id` is on a new mail that reused the id; a delete holds no later op back, in the drain or in a settle, and a delete refused for good rolls none back, while the later ops of a refused move stop at the first delete among them.
A delete its caller discarded unrun can leave an older op on the old mail owed on the row id a new mail then takes (PERSO-251), so each op also records the `Message-ID` its target row held when it was committed (`PendingOp::message`, a payload member that rows queued before it decode without): ops on one `target_message_id` hold each other back and roll each other back only when they were made for the same mail, and a move or flag rollback leaves alone a row that now holds another mail; an op that recorded none (an older move falls back on the `Message-ID` its rollback carries) is taken to be on the same mail, as before.
A caller whose `settling` op was parked that way finds it so at its next poll, which reads its own row after the older ops, and runs nothing; the drain reads each row again before running it, since its list of `queued` rows may predate the refusal.
The reverse order holds too (PERSO-241): before its server call, `run_and_settle` waits for every op committed earlier on its message that is still `queued` or `settling`, asking the drainer for a drain once and polling the store, and runs none of them itself, so the drain and the other caller each still run their own op exactly once.
It gives up when an older op has already been refused once (its retry waits out a backoff of 30 s or more) or is still owed after `SETTLE_PATIENCE` (60 s) or `SETTLE_CEILING` (240 s, under the CLI's five-minute timeout); the caller's op is then rolled back and discarded unrun, like a server refusal, and the error names the op it waited for.
It also gives up at once on an older `queued` op while the server refuses the account's login (`OlderOps::unless_login_refused`, PERSO-296): the drain holds such an op until a login succeeds, so the wait could only run out its patience, and the error says the earlier change is still queued and names the fix in the health check's words (`mp_core::mp_command::login_rejected_detail`: `the server rejected the IMAP password; set it with mp config set-password -A <account> imap`, the kind left out when the account uses one password for both logins, PERSO-297).
The patience is spent only while the account's turn is free (`OlderOps::paused_while`, probed through `AccountRuntime::turn_held`): a sync tick holds the turn for its whole body, or, on a full sync or a `-n` above 100, for each slice of its body (`AccountRuntime::body_in_slices`), and drains only at its head and its tail, so an op queued after the head drain waits for the tail or for the debounced drain after the tick, and that wait is the tick's rather than a drain that failed to come.
A settle hands back the `settling` ops a caller that is gone left behind (`recover_orphaned_settles`) before it opens its own `SettleScope`, because an open scope keeps every drain from recovering them, and one on its own message would otherwise hold it for its whole patience.
No cycle is possible: an op only waits for older ones, the drain behind an older `settling` or `queued` one and a caller behind an older owed one, and the oldest owed op on a message is never held, so it retires or parks within its budget and releases or rolls back the rest.
`mutate_with` in `src/daemon/methods/message.rs` takes the server as any `OpExecutor`, which is how the tests drive the `settle: true` path without a live server (PERSO-242).
A `settling` row left with no scope open in the process, because the daemon died mid-settle or could not retire it, is handed back to the drain as `queued` (`recover_orphaned_settles`), whose replay converges.
The synchronous settle does not converge every not-found, because a CLI invocation runs the op once in the process that enqueued it and so is never a crash replay; it reads one by the op's goal instead (PERSO-245).
A source folder that holds no copy of the message at all (`NotFoundOnServer::none_left`, set by both backends for `Resolved::Gone`) means another client moved or deleted it since the last sync: a delete has reached its goal and is retired with the local delete standing, while a move fails with "already moved or deleted elsewhere; the next sync will show where" and rolls back, since a success would hide where the mail went.
A folder that still holds copies other rows stand for, or copies the op cannot tell apart, is not that, and a delete there fails as before; a read toggle or star keeps its old behaviour (the IMAP arm skips a gone copy, the Graph read toggle reports the not-found).

### Drafts on the server

Every draft of an IMAP or Graph account is mirrored to the account's server Drafts folder (PERSO-139, PERSO-182); the file stays the truth.
A save the draft watcher settles owes a push when its bytes differ from the `draft_sync` row's hash, and the watcher, which opens no store, asks the account's runtime for a drain; the drain queues `ServerOp::PushDraft` (`draft_mirror::push::enqueue_owed`) and runs it like a queued archive: APPEND the rendering, read the new UID back by `Message-ID`, delete the copy the row named, write the row.
A draft the daemon creates carries `server_message_id` from its first byte (`draft_mirror::link_new_draft`, PERSO-231), so no push writes its file under the editor a client opens on it at once.
Only a file written outside mp gets the key at its first push, and a rewrite that dropped the key gets it back from the row.
A copy can be sent unedited from another client, so its body carries nothing private: the HTML part ends with a mark holding two hashes (`<!-- mp:copy v2 file=… src=… -->`), and the draft file, its `bcc:` emptied, rides in `X-Mailypoppins-Draft-Source` headers (`draft_mirror::carrier`).
The mark tells an unedited copy from one edited in Outlook, Apple Mail or the Proton app, which has lost it and is converted from its HTML with `htmd`; the headers let mp on another machine read the draft back whole, and a server that drops them (Proton Bridge) costs only that fidelity.
The minted `Message-ID` names the draft's id (`<mp-draft.<hex>.<id>@<domain>>`, `draft_mirror::mint_server_message_id`), and Bridge keeps it, so the other machine imports such a copy through its HTML under the draft's own id rather than as a foreign draft under a fresh one (PERSO-183); a `Message-ID` an earlier build minted names no id, and its draft still arrives under a fresh one.
After every sync body the runtime runs the reconcile (`draft_mirror::reconcile`) under its turn: it reads the Drafts folder directly, never ingesting it, and pulls a copy that changed, writes a conflict copy when both sides changed, retires a draft whose copy is gone, recovers a row a rebuilt store lost, deletes the copies of sent and discarded drafts, and imports a draft the other machine pushed or one started in Outlook, Apple Mail or the Proton app.
A pull re-hashes the file just before its rename and skips a draft saved since it was read; a pull also waits for an open outbox row or an armed undo-send hold.
An absence acts only when two reconciles in a row see it (`draft_absence`): a copy missing from the listing retires its draft into `drafts/.retired/` as `<name>.copy-gone.md`, which is no tombstone and comes back with its copy, and a row whose file is missing from `drafts/` (a line scan of every file's `id:` counts a draft whose YAML is half typed) keeps the copy in `.retired/` and deletes it.
A conflict copy whose original is in `.retired/` and no longer in `drafts/` is promoted, by the reconcile and by `enqueue_owed` alike (`reconcile::promote_orphaned_copies`, PERSO-395): staged with its `conflict_of` cleared, placed at the original's name or the first free one beside it, skipping a name whose `.html` companion a draft removed by hand left behind, and the copy removed unless it was saved meanwhile.
The copy is taken aside as `.<name>.mp-promoting` while it is checked; one a crash left there goes back to its name at the next reconcile's start (`reconcile::recover_promoting`), is dropped when the file at that name has the same bytes, or, when a save put a different draft there, becomes a conflict copy of it.
A conflict copy holding the id of a draft in `drafts/`, which is the promoted copy saved again by an editor that still had it open, takes a fresh id and that draft as its `conflict_of` instead, so no two files carry one id.
The promoted draft keeps its lineage in its own frontmatter, `replaces:` naming the original, so a store rebuild keeps it too: when the original's copy comes back (the other machine pushed it again), `reconcile::revive_as_conflict` brings the original back as a conflict copy of the promoted draft, a fresh id and the copy's text, beside it, and deletes the copy, so one draft stays active and the text of neither is lost.
The watcher derives each draft's `server` member from the mirror state the runtime hands it after every drain and reconcile.

The push, the reconcile and the send guard run against a `DraftsFolder` (`draft_mirror::folder`), IMAP's over the pool or Graph's (`draft_mirror::graph_folder`, PERSO-182), and are the same code for both.
Graph's is the well-known `drafts` folder, whatever it is called in the mailbox's language, and its requests (`graph::drafts`) ask for immutable ids and sign in through the login gate.
The trait speaks UIDs, so the Graph folder names each `(immutable id, changeKey)` it sees by a key from the `graph_draft_versions` table, minted in increasing order and never reused: an edit Outlook saves in place keeps the id and changes the `changeKey`, which is a new, higher key, as a new UID would be, and the reconcile pulls it like any changed copy.
A push creates a new copy from MIME and removes the old one with `permanentDelete`, rather than patching it in place: the copy carries the draft file in `X-Mailypoppins-Draft-Source` headers, which Graph sets only when it creates an item, so a patched copy would carry the previous file and read as edited elsewhere.
Every Graph removal, the push's, the reconcile's, the delete after a send and the claim, removes exactly one version, as `UID EXPUNGE` removes one UID: it reads the draft's `changeKey` and leaves a draft Outlook saved over since, then sends `permanentDelete` with `If-Match: W/"<changeKey>"`, a 404 or a 412 meaning not removed; removing by id alone would destroy whatever version the id holds by then.
A draft removed for good still answers by its immutable id, from Recoverable Items/Purges, with a new `changeKey` and the same MIME, and a second `permanentDelete` of it answers 403 `ErrorCannotDeleteObject` (PERSO-378): every read of a draft by id also asks its `parentFolderId`, an item outside the Drafts folder (whose id is read once per session) counts as gone, and so does that 403.
A copy that goes this way between the reconcile's listing and the read of its MIME is skipped, never read as an empty draft: the file and its row stay as they are, the older copies stay, and the next pass sees the copy gone.
The notes sync reads a note's message the same way: one outside the notes folder counts as gone (PERSO-422).
An Outlook save of the old copy that a push's removal left in place is newer than the push's copy but belongs to a draft that appeared before it (`DraftsFolder::concurrent_edit`, answered from the `item_key` of `graph_draft_versions`), so the reconcile keeps the local text as a conflict copy rather than pulling the save over it.
On IMAP, where `concurrent_edit` answers `false`, the same save is a newer copy without mp's mark beside the row's copy, which is still listed; since an Outlook save is expected to remove the message it edits, such a copy is read as an edit of an older copy and the local text is kept as a conflict copy too (PERSO-328). Should a client keep the message it edits, the cost is a conflict copy holding text the pulled copy also holds, never text lost.
A claim is such a removal this request made, and says why a copy was not removed: a 404 means another session took the copy first, most likely mp on the other machine sending it, so the row is put back as synced and the send refused, and a retry is refused as sent elsewhere rather than sending the draft twice; a changed `changeKey` (or a 412) is an edit saved while the send claimed the copy, which stays (the copies this machine wrote beside the row's are claimed first and the row's copy last, in a claim of its own that is skipped once anything came back edited, so the row's copy is still there for the reconcile to read the edit against), the `draft_sync` row the claim had forgotten is put back, and the send is refused as changed elsewhere, so the reconcile pulls the edit and a retry before it is refused the same way.
A send of a mirrored draft claims its server copy first (`draft_mirror::send_guard`), and refuses with nothing removed when the folder holds a copy the draft's `draft_sync` row does not name and this machine did not write (`send_guard::own_copies`: a copy carrying the file's own hash, from a push that died before its row, or an mp copy older than the row's, from a push whose removal of the old copy failed, is claimed with the rest): Outlook saved over it (in place on Graph, as a new copy on IMAP) or mp on the other machine pushed over it since the last reconcile, and claiming it would destroy that edit and send the older local text; the daemon then runs the reconcile, which pulls the edit for the user to review and send again (PERSO-182).
A draft with no row at all (a rebuilt store, a push that never wrote its row) has nothing to say which copy this machine last saw, so the guard claims only copies whose mark carries the file's own hash and refuses any other the same way (`send_guard::written_from_file`, PERSO-327); the reconcile then recovers the row, keeping the local text as a conflict copy when the copy differs, and the next send passes through the row.
During the claim the row is not forgotten but marked claiming (`draft_sync.claiming`) and forgotten once the claim settles; a claim that settles without this machine taking the copy (an edit stopped it, or another session removed it first) puts it back as synced, and one that fails, loses its answer or never ends (a crash, a restart) leaves it claiming, a row a retry still checks every copy against: a copy it does not name that this machine did not write refuses the send, and no copy at all is this machine's own earlier claim, so the send goes on.
The reconcile never retires a draft whose row is claiming: a copy it names that is still listed makes it synced again, and once two reconciles miss the copy the row is let go, which leaves the state a settled claim leaves and lets the owed-push scan put the draft back in Drafts.
A copy whose base64 MIME is above one Graph request (`graph::fits_mime_send`, 3.5 MB) is created as a staged send's draft is (PERSO-326): without its largest attachments (`send::graph_submit::strip_attachments`, which the staged send's plan shares), each then added in a request of its own, a POST up to 2.5 MB and an upload session above (`GraphClient::add_attachment`), and keyed with the `changeKey` the last upload left, since every file added changes it. Between the create and the last upload the copy's id sits in `graph_draft_builds`; a failed upload removes the copy and fails the push for the drain to retry, and a build a crash or a failed removal left is removed by the next listing or lookup (`GraphDraftsFolder::clear_builds`), never read as the file's own, which is safe because the push, the reconcile and the send's claim all run under the account's turn. Only a copy whose text alone is above the cap is refused before it is posted (`graph::drafts::copy_too_large`) as a `pending_ops::Unretryable`: the drain parks the push `failed` at once, the owed-push scan does not queue it again for the same file hash, so an edit pushes it again and a restart does not, and the draft stays local and sendable.
The Graph listing leaves out a draft a staged send created (an outbox row's or a cleanup's `Message-ID`), so the reconcile never imports a message on its way out.

### Send

`send::send_draft(&EmailDraft, &SendContext) -> SentDraft` is the one orchestration behind `mp draft send`, `mp draft send-approved` and both TUI send keys: it builds the bytes, commits the outbox row, submits over SMTP or Graph depending on which the context names, and retires the draft file.
Callers keep only what differs between them, the confirmation prompt, the wording of the result and the exit code.
Every caller reaches it through the daemon since P6-U2: the TUI's two send keys are `send.draft` and `send.approved` like the CLI's two commands, and the undo-send window in front of them is the daemon's scheduler rather than a timer in whichever client was open.

A reply or forward draft names its source in `in_reply_to:` / `forwarded_from:`, and `send::mark_source_after_send` is the one reader: after a successful submission it flags every local copy of that source `\Answered` or `$Forwarded` and enqueues the server half on the durable queue as a single `ServerOp::SetAnswered` naming every server folder the source is filed in (#TKT-0051, #0076).
The send path opens no IMAP session for this: it costs one `COMMIT`, and the drain writes the flag in every named folder over one session (`imap_client::add_flag_in_mailboxes`) at the next resume point.
Best effort throughout, which here is a durability statement: the enqueue happens strictly after delivery, touches no `outbox` row, and every error is logged and swallowed, so bookkeeping can neither fail nor re-send a message that already went out.
The op's rollback is `Rollback::None` on purpose: the answered bit records something that happened, so a server refusal is not a reason to un-say it; the next sync restates whatever the server holds.
A Graph account writes the local bit and queues nothing (answered lives in extended MAPI properties, #0042/#0055).

`src/send.rs` builds the message, then `DurableSend::begin` commits the raw bytes as a blob and a `pending_send` outbox row *before* SMTP opens.
Submission is per recipient: each recipient gets an individual envelope while the visible To and Cc headers are preserved for all, which gives per-recipient success and failure tracking.
`src/outbox.rs` owns the four-state machine (`pending_send`, `sent_pending_append`, `done`, `failed`) and the exactly-once marker: `submission_started_at` is committed immediately before the SMTP session opens, so a `pending_send` row found on restart says whether the transport was ever entered.
Rows that provably never reached it are resubmitted; rows that died inside it are parked in `failed` for a human and never auto re-sent.
A pass that reached no server for any recipient still owed (the lookup, the connect or the TLS handshake failed, `RecipientVerdict::Unreached`) is the other resubmission: its row stays `pending_send` one attempt older with those recipients as `unsent:` envelope lines, and the drains send it again under the backoff until `outbox::UNREACHED_RETRY_SECS` (24 hours) after its `created`, then park it in `failed` with a `retry-stopped:` line (PERSO-330); a pass with any recipient the server gave no verdict for is parked at once, as before, since a re-send could deliver it twice.
That sweep runs on every drain, not only after a restart, so a send or a resume holds its row's `outbox::LiveSubmission` slot from before the marker until its verdict is committed, and the sweep and the resumes leave a held row alone (PERSO-280).
A resume reads each row again once it holds that slot and decides on that copy, its backoff and its day of retries included: the sweep's copy may predate a pass of a drain outside the account's turn (`mp outbox retry`, a guarded `mp sync --mailbox`), and resending from it would deliver again to a recipient that pass reached.
The APPEND to the server's Sent mailbox is retried until acknowledged, and any attempt that is not the row's first searches Sent by Message-ID before appending so it cannot duplicate.
`attempts` is incremented immediately before the request goes out rather than after it comes back (#0116), which is what makes an attempt whose process died look like the retry it is.
The drain itself runs under the per-account engine lock (`outbox::drain_guarded`), because every send drains the account to file its own copy and unguarded drains APPEND each other's rows; a drain refused the lock does nothing, and the holder sweeps again to file what it left.
Accounts whose server files its own Sent copy (Gmail, Graph, Proton) skip the APPEND entirely.
A fully sent draft with a durable record behind it is moved from `drafts/` into `drafts/.retired/`, which the drafts mirror reads as a tombstone and prunes after 30 days; anything less keeps its file.
On an account that mirrors its drafts (#0143) the envelope also names the draft's server copy (`draft-copy:`), and the transition out of `pending_send` that finds every recipient delivered queues its delete (`ServerOp::DeleteDraft`) beside the state change; the submission itself never waits on it.

Because SMTP runs once per recipient, a submission has one verdict per recipient rather than one verdict (#0063).
The verdicts are committed to the row's `envelope` column: `delivered` is what a retry skips, `rejected` is what the user is told about, and what is in neither is what the next pass attempts.
A recipient that answered 250 is therefore never spoken to twice, whatever else the pass did, and a 5xx stops that recipient instead of being retried forever.
A row with a recipient that gave no verdict at all is parked in `failed` as before; a row that reached some recipients and was refused by others reaches `done` and keeps a note in `last_error`, which is what keeps it listed by `mp outbox list` and counted in the TUI's outbox badge until it is discarded.

One draft is one submission at a time.
Every build mints a fresh `Message-ID`, so a second send of the same draft would look like an unrelated message to both the outbox and the Sent dedup search; the envelope therefore carries the draft key, `outbox::enqueue` refuses a draft that already has an open row, and `send_draft` holds a process-wide slot per draft so the TUI's cursor send and approved batch cannot both submit it.

A Graph account submits through `send::graph_submit`, from the same RFC 822 bytes the outbox row holds.
A message whose base64 MIME fits one request (3.5 MB) goes as one MIME `/me/sendMail`, which keeps our `Message-ID`, `In-Reply-To` and `References` (PERSO-144).
A larger one is staged: a draft created from the same MIME with its largest attachments taken out, those attachments added to the draft one request each (a POST under 2.5 MB, an upload session above), then `POST /me/messages/{id}/send`.
The draft keeps every header the small path sends, so a large reply threads in Outlook like a small one; this was chosen over `createReply` on the parent because it keeps our `Message-ID`, needs no Graph id of the parent, and serves forwards and new messages too.
Only a body too large for any MIME request still goes as the JSON resource, staged the same way, and that one carries no threading headers, since Graph accepts only `x-` names in `internetMessageHeaders`.
The marker is committed immediately before the one request that delivers (`sendMail` or the draft's `send`), never before creating or filling a draft, and the draft's Graph id goes into the row's envelope (`graph-draft:`) as soon as it exists.
A JSON draft gets an Exchange `Message-ID`, so it carries ours in a `singleValueExtendedProperty` (`graph::MESSAGE_ID_PROPERTY`), and every lookup reads it as well as `internetMessageId`.
The resume (`graph_submit::resume_rows`) settles every Graph `pending_send` row instead of sweeping it: with no marker it discards whatever an interrupted attempt left in Drafts under our `Message-ID` or the recorded id and submits afresh; with a marker it asks the mailbox, records a copy in Sent Items as sent, reads the recorded draft by its id 600 s after its send and sends that same draft again if it is still in Drafts, waits while it sits in the Outbox, and parks the row in `failed` when nothing is there.
Only a 4xx, or Graph's throttling (429, a 503 with `Retry-After`), proves a delivering request sent nothing: `sendMail` and `/send` answer 202 and finish later, so any other 5xx, a lost answer and a 404 on a draft's `/send` all leave the row `pending_send` with its marker for that same reconciliation, the draft kept.
A resume leaves alone any row whose draft a send in this process still holds, on both transports, and a resume that records a row as sent retires the draft file it was built from (`send::retire_draft_of_row`), so `mp draft send-approved` cannot send it again; `send_draft` also refuses a draft whose newest row is `done` unless the file names that send's `Message-ID`.
A row with no marker whose recorded draft is no longer a plain draft in Drafts is given a marker and settled the same way, never resent, and a send whose marker does not commit does not go out.
Every request of the staged send carries `Prefer: IdType="ImmutableId"`, so the recorded draft id follows the item into the Outbox and Sent Items.
`mp outbox discard` on a Graph row deletes it at once, offline too, and commits a server cleanup (the `graph_cleanups` table, carried across a store rebuild like the outbox) that the next Graph resume carries out; it never deletes an item that has left Drafts.
`send_draft` also refuses a draft whose newest row failed after its send started, pointing at `mp outbox retry` or `mp outbox discard` for that row.
`mp outbox discard` of a row carrying an invitation version some recipient may hold files the copy in the local Sent mailbox at once and, on an account that APPENDs its own copies, keeps the row in `sent_pending_append` marked discarded (an `Envelope` line, no schema change) so the drain files the copy in the server's Sent folder too: the agenda's version would otherwise live only in the store, which a rebuild drops (PERSO-304). The row is out of `mp outbox list` and the counts, refuses a second discard or a retry, releases its draft, and is given up, the copy staying local, only when the server itself refused the Sent search or the APPEND (`outbox::SentRefused`, which `ImapSentMailbox` attaches to a `NO` or `BAD` whose RFC 5530 code, if any, is not one that says the server is busy or the session is the matter) again a week after its first refusal, which the envelope records; a row given up is `done` with a note that keeps it listed until it is discarded.
A row that fails with proof that nothing went out (a clean pre-submission failure, a refusal from every SMTP recipient, a 4xx from Graph) has its marker cleared, so it does not hold a corrected resend; only the ambiguous failures keep it.

The SMTP login goes through the same list of refused logins as the IMAP one (`src/login_gate.rs`, PERSO-296), in `send::submit_over`, where a refused password is kept under the user name and the password hash, so an IMAP refusal of the user and password the SMTP login presents holds the SMTP login too, without dialling.
The SMTP dial reports the login taken at the first reply past it (`send::LoginWatch`), not after the last recipient, so its mark does not hold the IMAP tick and watcher of a shared password while the rest of a large send uploads.
The SMTP login counts as taken, which resets the row, when a recipient is delivered or answered with a reply only a logged-in session gets (`send::answered_past_login`: 450 to 455 and 550 to 555 but 554, the replies to MAIL, RCPT and DATA), so a send whose every recipient is refused still resets it.
A `535`, or any permanent reply carrying the enhanced code `5.7.8`, is the server refusing the login: it is recorded, the per-recipient loop stops there instead of logging in again for each recipient, and the submission fails with the `LoginRejected` error unless a recipient took the message first.
The outbox records that as `SubmitOutcome::LoginRefused`: the marker goes back to NULL, the row stays `pending_send` with no attempt spent and its retry time kept, and no recipient is marked refused, where a 535 used to park the row `failed` as refused by every recipient.
While the refusal is held every drain fails at once without dialling, and the resume stops at the first held row, the login being the same for the rest; a send the user starts (`send.draft`, `send.approved`, `send.invite`, `send.outbox_retry`, `calendar.rsvp` and the iMIP reply of `event.respond`, all through `daemon::methods::send::user_started_send`) and `config.set_password` let go of it, so the next submission asks the server again.
The live send's error says the message waits in the outbox and names `mp config set-password -A <account> smtp` (`mp_core::mp_command::login_rejected_detail`), or without `smtp` when the account uses one password for both logins (`login_gate::shared_password`: no IMAP password stored, no SMTP one, or the two equal; PERSO-297).

A Graph account's token refresh goes through the same list (`graph::access_token`, behind `GraphClient::new_async` and `GraphClient::refresh_token`, so every Graph caller), keyed by the account and a hash of its refresh token.
A refresh Entra answers with `invalid_grant` (`oauth2::RefreshRejected`: the refresh token expired or was revoked, or its consent withdrawn) is recorded, and for an hour from the first refusal (no graduated hold: `invalid_grant` is Entra's final word on the refresh token, which only a new sign-in replaces) every Graph call of the account fails at once with the same `LoginRejected` instead of asking the token endpoint on every tick, watcher round and queued change; a throttle or an outage is retried as before.
The tick fails on it, queued changes wait with no attempt spent, queued sends stay `pending_send`, and health and `account.credentials` name the sign-in (`rejected_logins: ["graph"]`, `the sign-in expired or was revoked; sign in again with mp config oauth2-login -A <account>`).
A new sign-in writes a new refresh token, which the list does not hold, and `config.oauth2_login` answers the refusal as `config.set_password` does, through `answered_refused_login` in `daemon/methods/config.rs`: it lets go of the entry, asks the account's drain at once, so the queued sends and changes go out without waiting for the tick, and re-evaluates the checks; a sync or a send the user starts asks again as well.

## Sync backends

Two transports, one ingest path and one `SyncResult` shape: IMAP/SMTP for password accounts, on-premises Exchange included, and Microsoft Graph REST for Microsoft 365 accounts (see [auth.md](auth.md)).
TUI actions branch on `app.is_graph()`.

The shared half is `src/sync/` (#0059): the sync types (`SyncTarget`, `SyncResult`, `FreshObservation`, `MailboxListing`, `BodyBatch`), the `SyncBackend` trait, and `sync::engine::run_sync`, which is the orchestration itself: skip lists, ingest, arrival marks, the #0074 ingest-failure bound, flags, cursors and the deferred prune pass.
Since #0122 the live callers reach it through `sync::engine::run_sync_guarded`, which runs the pass under the per-account engine lock: a process that cannot take the lock returns `Ok(None)` before the transport is touched, so a second `mp sync` or an open TUI no longer downloads and ingests the same window into the same store.
`run_sync` itself stays lock-free, so the fake-backend engine tests drive the mechanism without a lock file, and the refusal is a success everywhere (`mp sync` prints `Sync skipped: another engine is syncing '<account>'; leaving the ingest to it` and exits 0, the TUI shows the same sentence as an info status line).
`SyncBackend` has `known`, which reads one target's skip list from the store before any network call in the backend's own shape (IMAP's UIDs under their UIDVALIDITY, Graph's Message-IDs and stored delta link), `list_targets`, which lists every target's window without downloading a body, `next_batch`, which downloads one batch of one target's new bodies per call (PERSO-300), and two defaulted hooks, `new_mail` (what counts as a new-mail notification) and `finish_target` (the backend's own work once a target is closed); the network methods take `&mut self`, which is where a backend keeps what outlives one call (each target's body pass between batches, a Graph folder's listing until its finish).
A listing states the cursor shape it observed (`Observed`: an IMAP `SELECT`, a whole Graph folder, or a change set or short listing that records no count), which flags it states (`FlagScope`: IMAP's whole set, or Graph's read state and last verb, merged), and offers a resume point (`ResumePoint`: a CONDSTORE mark or a Graph delta link) that the engine records only off a pass that earned it; a listing that found the stored resume point stale has it cleared before any target is ingested.
UIDs in the trait are the store's `i64`, so a Graph row's `graph_uid` hash travels as is and IMAP converts at its edge (PERSO-213).
The engine ingests each batch before it asks for the next and walks the targets one at a time, so a pass holds one batch of bodies in memory whatever the size of the mailbox; until PERSO-300 every mailbox was downloaded whole before the first was ingested, and a full sync of a 6,360-message folder peaked at about 8 GB.
The seam's first payoff is that the engine is driven by a fake backend in `src/sync/engine.rs`'s tests, offline, over the properties that used to be verifiable only against a live server.
`SyncBackend`'s methods are native async fns in the trait, so their futures are not `Send`; callers await it in place, and spawning a sync onto another task would need a `Send` bound first (noted in #0041).
Both transports run on the engine since PERSO-213: the IMAP backend below and `graph::GraphBackend` (`src/graph/backend.rs`), which lists its folders one after another (the stop is asked between two listings, `StopPoint::Listing`) and downloads a `/$batch` of 20 per `next_batch`, so a Graph folder's bodies are no longer held whole before ingest (PERSO-301).

### IMAP

The backend is `ImapBackend` in `src/imap_client/store_sync.rs`, and `sync_mailboxes()` is now the wiring that hands it and the store to `sync::engine::run_sync_guarded`; it returns `Option<SyncResult>`, `None` being the refused lock (#0122).
The Graph pass (`graph::sync_mailboxes`) runs `run_sync` unguarded: `mp sync --mailbox`, `--dry-run` and a first sync of a Graph account take no engine lock yet.

IMAP sessions are persistent and shared, not one per operation (#0041, owner-approved rewrite of the old invariant).
`src/imap_client/pool.rs` keeps authenticated sessions for the life of the process, keyed by `host:port/username`; every IMAP path borrows one with `pool::checkout()` and returns it by dropping the guard, so a sync, a queued archive and a post-send flag write no longer each pay TCP + TLS + LOGIN.
What makes reuse safe: every borrower `SELECT`s (a borrowed connection's selected mailbox is whatever the last one left), a session idle over 20 s is `NOOP`-probed on checkout and one idle over 10 min is dropped rather than probed, connecting retries with backoff unless the server refused the login, and a borrower whose op failed poisons the session instead of returning it, because a half-read response would be misread as the next borrower's answer.
The IDLE watcher (`watch.rs`) is deliberately unpooled: IDLE blocks its connection for its whole duration, so it takes a dedicated one, which is the ticket's second connection.
After the login, the deadline of every IMAP command is on silence, not on the command (`src/imap_client/silence.rs`, PERSO-394): `ImapStream` starts a clock when a read or write finds the connection not ready and stops it at the next byte either way, counted on the TCP stream beneath TLS (`silence::Raw`, where a record trickling in over a slow link moves before TLS can hand any of it up), so a large FETCH that keeps receiving is never cut, while a connection that sends nothing for `SILENCE_LIMIT` (120 s, Graph's read timeout) fails the waiting command with a `WentSilent` error naming the server and the command, read off the last command line written.
The failure is sticky, since a cut mid-answer leaves the stream's state unknown: every later read or write fails at once, the pool's guard drops a session whose stream went silent instead of returning it, a failed post-login CAPABILITY on such a stream fails the checkout, and the sync pass ends on a silence (`imap_client::went_silent`), in a mailbox's listing or its body download, as it does on a refused login, rather than waiting out the same silence once per mailbox.
Only the IDLE wait is exempt (`ImapStream::exempt_from_silence`), bounded by an absolute deadline of its own (`watch::idle_wait`, since async-imap's timeout restarts at every line and a server saying `* OK Still here` would hold it forever) and by the TCP keepalive every IMAP socket carries (60 s idle, 15 s interval); the dial keeps its own `LOGIN_DEADLINE` below.
Every login, pooled or not, goes through `open_imap_session`, which keeps the logins the server refused (`src/login_gate.rs`, PERSO-296, the one list the SMTP login and the Graph token refresh share): a `NO` to LOGIN with no response code (Exchange's `NO LOGIN failed.`) or with one of RFC 5530's codes about the credential (`AUTHENTICATIONFAILED`, `AUTHORIZATIONFAILED`, `EXPIRED`) is recorded under the user name (ASCII-lowercased) and a hash of the password, not under the server or the account, so an account's IMAP and SMTP logins that present one user and one password share one row whatever their hosts, two accounts logging in as one user share it too, and two user names are two rows even with one password; while its hold runs every login with that user and password fails at once without dialling and the pool does not retry it.
The one case this gets wrong is two unrelated servers with one user name and one password, which share a row; keying by host would split the TUM's two hosts, the case the schedule exists for.
The hold grows with the refusals of that password in a row at either login (`login_gate::hold`): 2 minutes after the first, 10 after the second, an hour from the third on, and a server that refuses a correct one for a minute (xmail.mwn.de answered `NO LOGIN failed.` to it twice 30 s apart, and took it on the attempts around) stops the mail for 2 minutes rather than an hour.
Two passwords (IMAP and SMTP passwords that differ, or one changed at one login only) are two rows with a schedule each.
When a hold ends, the first dial of the row marks it in flight (`login_gate::dial`, a `Dial` guard that clears the mark on every outcome, a cancelled task included) and every other dial of the row is answered as held until it answers, told that a login with the password is being tried right now, so a wrong password reaches the server 3 times in the first hour after its first refusal and once an hour after, with the sync tick, the IDLE watcher and the outbox drain racing at each hold end.
No dial keeps the mark past `login_gate::LOGIN_DEADLINE` (60 s): the IMAP dial bounds its greeting, STARTTLS, TLS handshake and LOGIN with it from the end of its TCP connect, the Graph token refresh its whole request, and an SMTP submission, where lettre bounds only the TCP connect and the login cannot be told from the first recipient's upload, counts it from the start of the send, the connect, greeting, EHLO and TLS included, and goes on past it; its transport gives each resolved address's TCP connect 30 s (`send::SMTP_CONNECT_TIMEOUT`, lettre's `timeout`, which bounds that connect and nothing after it), so a connect that never completes fails before the deadline as an error the gate does not count, while a greeting or EHLO stalled after the connect still counts.
A login that got no answer by the deadline, made with a password the row holds a refusal of, counts as one more step of the row's hold (`Dial::unanswered`), holding from then on as a refusal would, since the missing answer may well have been one, and the answer from the list says the server has not answered a later login; the IMAP dial counts it only when the LOGIN step ran out, not a greeting, STARTTLS or TLS handshake before it, while SMTP, which cannot tell whether AUTH went out, counts every unanswered deadline; a password never refused records nothing.
So a server slower than the deadline to refuse still sees a wrong password 3 times in the first hour, and on a slow link the IMAP login of a shared password waits instead of being refused beside a late SMTP AUTH in the same step; a mark older than the deadline plus a margin (`MARK_LIFETIME`, 3 minutes) holds nothing, whatever left it.
A password never refused carries no mark and is dialled concurrently, so its first refusal may come back from every dial under way then, at most one per task that dials; they count as one refusal.
A success at any login of the row drops the row and its count for all of them; a new password is not on the list and starts a row of its own; the answer from the list names the time the server is asked again.
A `NO` with any other code (the temporary `UNAVAILABLE`, `INUSE`, `LIMIT`, `SERVERBUG`, Gmail's `ALERT` over its connection or bandwidth limits, `CONTACTADMIN`, an unknown one) is no certain answer about the password: it is retried like a failed connection and never recorded.
async-imap renders the answer as `code: {code:?}, info: {info:?}`, where a code imap-proto parses (`ALERT`) is `Some(..)` and RFC 5530's, which it does not know, stay at the start of the text, so `imap_client::is_rejection` reads both halves.
`config.set_password` (either password, since the IMAP login falls back to the SMTP one) and a sync the user starts (`sync.quick`, `sync.full`) end the hold of the password that login dials with, read where the dial reads it, and of no other, and let go of a dial of the row in flight, so the user's own dial asks the server at once beside it (one more login per user action, and the superseded dial's late end leaves the new mark alone), and keep its count, so a refusal right after is the next in the row, a new password misses it, and `config.probe` dials past the list.
The daemon keeps the list in `<data_dir>/login-holds.json` (`login_gate::keep`, `src/login_gate/holds_file.rs`, PERSO-309), so the daemon that starts next, a profile daemon that stopped a minute after its last client included, holds a refused password for what is left of its hold, counts the next refusal as the next step, and reports the refusal in its health check before any dial.
The file is one per data directory, which a profile has to itself, and it lies beside the stores and in none: a row is a user name and a secret two accounts may share, and a rebuilt store must not forget a hold.
It holds no secret: the list compares, and the file keeps, HMAC-SHA256 of the secret under 32 random bytes that only the active secrets backend holds, as the entry `login-gate-key` ([secrets.md](secrets.md), "The login gate's key"), so testing a password guess against the file takes what reading the password itself takes on either backend, and a file copied without the secrets holds nothing.
`login_gate::keep` reads the key once the secrets backend is open, at the daemon's start (after `open_secrets_backend` in `lifecycle::run`) and at the reload that brings a daemon its first configuration, on a blocking thread each time (`daemon::config::login_gate_task`), as the backend itself is opened; a backend that holds no key gets one with the first row that is kept, so a daemon that meets no refusal writes no secret.
`config.reset_secrets` empties the encrypted file under the running daemon, which still hashes under the key: `login_gate::secrets_reset` leaves the list as it is, in memory and in the file, and puts the key back with the next row that is kept, at once when the list holds one, so the daemon that starts next reads what was refused before and after the reset, and with the encrypted-file backend, while a refusal is held, every reset is followed by a new `secrets.enc` whose one entry is the key (with `secrets_backend = "keyring"` the reset leaves the key in the keyring and nothing is written).
The daemon calls it after every reset that ran, one that failed on a file it could not remove included, since `secrets.enc` is the first thing a reset removes, and opens the backend before it by the rule of the start (`open_secrets_backend`: only for a configuration that loaded), which is where a daemon that started over a file it could not decrypt gets its backend; a daemon with no configuration, or one that does not load, chooses no backend at a reset and takes the kind its first configuration names, and a reset refused for its parameters removed nothing and does none of this.
The list is kept from a call of `keep` alone (the start, that reload, a reset), so a backend another method opens lazily leaves it in memory until the next of the three.
A daemon that started over a secrets file it could not decrypt opened no backend, read no kept refusal and held its list in memory; it keeps the list from the reset on, under the key it has hashed under since its first login (`KeyOrigin::Early`: a Graph account's first tick asks the gate before any backend is open, and `keep` gives that key to a backend that holds none), and the rows it recorded meanwhile replace the file it could not read.
A row carries its identity, that hash, the count of refusals in a row, the end of its hold on the wall clock, the server's answer and the logins that present the secret; at a start a hold runs for the time the file leaves it and for the length of its step at most, so a wall clock set back while no daemon ran holds a password for one step from the first start after it and no longer (that start writes the new end, and the starts after it go on from what is left of that step), a hold that ended is held again by a clock set back to before its end, for what is then left of it, and a row whose hold ended over 30 days ago is dropped.
A save happens under the gate's lock at the change, replaces the file atomically (mode 0600) under the `flock` of `login-holds.lock` and changes only the rows its own list changed, so a daemon stopping while the next starts keeps the other's rows.
Only an answer of the server writes a whole row (a refusal, a login it did not answer) or ends one (a login it took, a password replaced); what a list learns otherwise (another login presents the password, the user ended the hold, a start cut the hold to its step) reaches the file's row only if the file still has it, as its logins and an earlier end of the same step, so a row the other daemon ended on an accepted login is not written back and a step it recorded stays.
A file that cannot be read, is no such list or was written under another key (the secrets backend lost its key while no daemon held it: a reboot with the keyring backend on Linux, a secrets file that no longer decrypts) is logged, starts the daemon with no hold and is removed at that start, a save that fails is logged once and tried again 30 seconds later, and while the secrets backend cannot be read or takes no key the list stays in memory; none of these stops a daemon from starting.
`config.set_password` also asks the account's runtime for a drain and re-evaluates the health checks, so what the refusal held goes out at once.
A tick whose login was refused ends with that error at the first mailbox, quick or full, so its outcome is `failed`, and the fetch logs in once before it fans out across the mailboxes, so a refusal is on the list before a second mailbox asks.
A queued op (a move, a flag, a drafts-mirror push) whose run fails at a refused login spends no attempt, keeps its retry time, records the refusal as its `last_error`, and stays `queued` as still open, the way an op waiting behind an older one does, for as long as the login is refused: the server never saw the op, and the hold outlasts the `MAX_ATTEMPTS` budget, which would otherwise roll the user's change back unasked; it runs on the first drain after a login succeeds.
The opposite case, an op the server can never take as it stands (`pending_ops::Unretryable`, today a Graph draft copy too large for one request), is parked `failed` at its first refusal rather than after the budget, its `last_error` opening with `not retried: `, which keeps a drafts-mirror push for the same draft file and attachment sizes from being queued again after the cool-down.
A move into a folder the server says it does not have (`ops::MailboxMissingOnServer`: a `NO` to the COPY or MOVE with `[TRYCREATE]` or `[NONEXISTENT]`, or one whose text says the destination does not exist, `imap_client::words::names_a_missing_mailbox`) is parked `failed` at its first refusal too and rolled back, its `last_error` the server's words as before (PERSO-390): retrying it would only fail again, and the rollback puts the message back where the user sees it; a refusal for any other reason keeps the budget.
The `account:<name>` health check names such a folder before a move is refused, from the store's last listing (`catalogue::unlisted_role_folders`).

IMAP allows one SELECTed mailbox per connection, so the mailboxes are listed in parallel, each on its own borrowed session, up to `imap.fetch_concurrency` at once (default 4, clamped to [1, 8]); #0005.
The fan-out stops at the first listing whose server went silent (PERSO-396): the listings still in flight are dropped, every mailbox from there on answers with that silence, and the pass pays one silence limit rather than one per batch; a listing borrows its session through `PooledSession::command`, so a session dropped before `check` settled its command is never pooled with its answer unread.
The store reads that seed each listing happen serially first, the listings overlap, and the bodies are then downloaded and ingested serially in target order, a chunk at a time, so `buffered` (which preserves input order) keeps the #0072 prune ordering and the single-writer SQLite discipline intact.
A mailbox's body pass borrows a session at its first chunk, `SELECT`s the mailbox again and checks its UIDVALIDITY against the listing's, and returns the session when the pass ends (PERSO-300).
Per mailbox, `UID SEARCH ALL` gives the UID list, the last `limit` UIDs are the window, pass 1 fetches `(UID FLAGS)` over the whole window and pass 2 downloads `BODY.PEEK[]` only for UIDs the store does not hold.
The store answers "which UIDs do I hold" with one query, so there is no local scan and no dedup pass.
Pass 2 is chunked (20 UIDs per `UID FETCH`, newest chunk first) and, on a tick of the account's runtime, bounded by `imap.body_fetch_deadline_secs` (default 30, clamped to [0, 600], 0 unbounded); the guarded pass (`mp sync --mailbox`, `mp sync --dry-run`, an account's first sync) passes no budget (#0113).
A `mp sync` of the whole account runs as a runtime tick while the daemon is the account's engine, so it carries the budget too; a `-n` above the usual 100 and a full tick (`--full`) spend it slice after slice until no mailbox stopped at it, letting go of the account's turn between two slices (`tick_time`, `AccountRuntime::body_in_slices`), since the bodies a cut full pass leaves are below every quick window.
Such a `mp sync` that arrives while a tick runs does not answer with it, since that tick may have read the server before the user's last change: it waits for that tick to end and then for one that starts after it was asked, a single follow-up every pass that waited on the same tick shares (PERSO-258); the scheduler, the watcher and the drainer join the tick in flight instead.
The budget is the pass's, all its mailboxes together, and not each mailbox's (PERSO-300): the mailboxes download one after another, and a budget per mailbox let a tick catching up six of them spend six while every other account waited behind it.
Once it is spent, the mailbox in hand and every mailbox after it in the pass close short, and the next pass picks them up.
It is measured against the network time the body downloads have spent, the listings that run in parallel before them not included, and not against the wall clock, which also runs through the ingest of every chunk.
The budget is checked between chunks and never inside one, because abandoning a `UID FETCH` mid-stream would poison the pooled session; a pass that stops ends with `BodyBatch::Done { complete: false }`, which suspends every prune in the pass and blocks the modseq, and the rest resumes from the cursor on the next pass.
IMAP supports implicit TLS (port 993) and STARTTLS (any other port, for example 1143 for Proton Bridge); the `ImapStream` wrapper injects a fake greeting for STARTTLS because `async_imap` expects one.

### Graph

The client and its orchestrator are `src/graph.rs`.
The folder enumeration returns every message's `internetMessageId`, read flag and received date; the messages the store does not hold are downloaded by id, twenty per `/$batch` call, newest first so a capped pass still takes the arrivals a user is waiting for.
Graph never returns RFC822, so rows get `raw_blob` NULL and the HTML part is stored as an `html` blob instead.
The download's `$select` adds `conversationId` and its `$expand` the two single-value extended properties `String 0x1042` (`In-Reply-To`) and `String 0x1039` (`References`), which thread the row as the [Threading](#threading) section describes; `internetMessageHeaders` would carry the same headers at about 9 KB per message against 0.4 KB, and `/messages/delta` refuses the `$expand`, which nothing needs since the download is by id.
Graph has no UID, so the row's `uid` is a 63-bit hash of the Message-ID (`ingest::graph_uid`), which keeps the `(account, mailbox, uid)` identity meaningful.
Since #0055 the orchestration mirrors the IMAP one line for line, prune pass included.
The enumeration is keyed on the trimmed `internetMessageId`, walks the folder newest-first, and reports whether it saw all of it; #0065 turned that report into the prune's precondition.

Since #0042 a quick sync may replace that enumeration with a `/messages/delta` walk from the token in `sync_cursors.deltalink`.
The token means "at the moment it was minted, the store held every message the folder listed", and every rule around it exists to keep that true: it is minted with `$deltatoken=latest` *before* the enumeration it is stored alongside, only by a pass that saw the whole folder and wrote every message in it, and only together with the folder id it is bound to.
A full sync always relists, which is the periodic whole-folder observation the prune leans on; a quick sync takes the delta only on an exact match (`delta_verdict`), and 410, 404, an unparseable page, a page-cap and a chain that ends without a `@odata.deltaLink` all throw the token away and enumerate in the same pass.
Graph's UIDVALIDITY equivalent is the folder id: a token is bound to one, so an `Archive` deleted and recreated under the same config is a different folder and its token is dropped.
Deletions are the one thing the delta does not resolve: a `@removed` entry names the message by Graph id and the store keys Graph rows on `internetMessageId`, so a pass whose delta reports a removal escalates to the full enumeration and the prune keeps its existing `known − enumerated` source of truth with the #0065/#0072/#0074 gates on unchanged inputs.

### Watchers

One IMAP IDLE round per password account, and one polling round per Graph account that compares the *set* of inbox ids rather than its cardinality.
Both live in the daemon's account runtime since P5-U8 (`src/daemon/runtime/watcher.rs`), one per account beside its tick and its read pool, and both widen their retry interval after consecutive failures instead of hammering a server that is down.
A round that sees the mailbox move runs one quick tick and publishes what changed as events, so every connected client converges without a tick-specific rule.
No IDLE runs during that tick, so an IMAP round starts by comparing the mailbox's `EXISTS`, `UIDNEXT` and `UIDVALIDITY` with the state the previous round left (`imap_client::watch_mailbox_since`) and reports a change at once when they differ, which is what ticks for a change that landed mid-tick (PERSO-240); the Graph poller compares id sets across rounds and needs nothing more.
A runtime whose engine lock is held by another process does not watch, because the engine holding it is watching the same mailbox.
A watcher hears one mailbox, so each ready IMAP or Graph account also runs a scheduler (`src/daemon/runtime/scheduler.rs`, #0134): one quick tick once the account has gone `[accounts.imap] sync_interval_secs` (default 900, `0` off, at least 60) without a tick of any origin, which is what reaches the other mailboxes, a backed-off queued op, a deadline-cut body fetch, a dead IDLE connection and a daemon with no client.
The runtime records when each tick that ran a body finished (`AccountRuntime::completed_ticks`), and a manual sync or a watcher tick moves the scheduled one back; a drain and a `mp sync --mailbox` do not.
A Graph account's tick body is `graph::sync_mailboxes` over every folder the account's mailbox catalogue syncs (`sync_once_graph` in `src/daemon/runtime/account.rs`, #0141): a quick tick downloads at most 100 new messages per mailbox and walks the `/messages/delta` token where one is stored, a full tick relists every folder.
After every tick that ran a body, an account with `[[accounts.hooks]]` also runs its hook runner (`src/daemon/runtime/hook_runner.rs`, #0135), which scans the rows above each hook's cursor, checks them against the hook's `match` table (`src/daemon/hooks/auth.rs`: the sender is authenticated from the receiving server's own topmost `Authentication-Results`, never from `From:` alone), saves the cursor to `<account_dir>/hooks-state.json` and then runs the claimed commands with the message as JSON on stdin (`src/daemon/hooks/`).
After every such tick each ready account with a server, IMAP or Graph, also runs its blocked-senders runner (`src/daemon/runtime/sender_runner.rs`, PERSO-261), which judges the Inbox rows that arrived since its last scan against the one block list the daemon keeps for every account in `<data_dir>/blocked-senders.json` and moves the ones whose `From` address it names to the account's Junk folder through `mutations::queue_move`, the path `message.move` takes, then asks for a drain so the server half (an IMAP `MOVE`, a Graph move) runs soon (`src/daemon/senders.rs`).
A row is judged once, by the store's `messages.sender_judged` mark, which a local move keeps, so a message the user moved back to the Inbox stays there; a copy moved back from another client arrives as a new row and is recognised by the Message-IDs the store remembers moving.
The mark and the memory live in the store, which is disposable: a rebuilt store arms again once its Inbox has synced and judges only what arrives after that.
An account whose catalogue resolves no Junk folder keeps the mail and the log says so; nothing is set on the server, so blocked mail moves only while the daemon runs.
The same accounts run an arrival runner (`src/daemon/runtime/arrival_runner.rs`, PERSO-186): a tick queues on the runtime the inbox mail its pass announced as new and moves the judging record (`AccountRuntime::judging`), which a `mp sync --mailbox` that announced mail moves too without counting as a tick for the scheduler, each judge records the value it is done with (`AccountRuntime::judged`), and once the blocked senders and any hooks are done the runner reads the rows again (`src/daemon/arrivals.rs`) and publishes the unread Inbox mail from neither a blocked sender nor the account itself as `mail.arrived`, naming the presenter a reminder would get.
What a pass announces as new is `sync::NewMail`: on IMAP an inbox UID above the top its cursor recorded, on Graph an inbox row dated after the newest row the account held when the pass began (PERSO-172), so the first sync of a store announces nothing under either.
The Graph floor leaves out the Sent mailbox while the account has no `sync_cursors` row (PERSO-368): a rebuilt store drains its outbox before its first sync, and the Sent copy dated when its mail was queued would make the inbox mail of that sync dated after it look new; once a pass has recorded a cursor, Sent counts, so an account whose only held mail is what it sent still announces an arrival.
Which mail deserves a notification is the daemon's to decide; a client raises the notification it is named presenter of, and nothing else.
The watcher, the scheduler and the drainer publish through `src/daemon/runtime/publish.rs`, which commits the tick's `sync.completed` and one count change per mailbox whose counts differ from the canonical state's.
Changes on a non-active account set `has_unseen` in the TUI, which is the badge in the status bar.

## Server calendar

PERSO-200 gives every account a calendar view over two sources: the server calendar of an account with a calendar backend, and the iMIP invitation mails every account holds ([calendar.md](../.agents/plans/calendar.md) carries the design, [daemon-protocol.md](daemon-protocol.md#the-server-calendar) the wire shapes).
Phase 1 builds the engine against Microsoft Graph, phase 3 adds EWS for on-premises Exchange and phase 4 a generic CalDAV backend.

### Event model and backends

`mp-core/calendar_model.rs` is the neutral model every backend converts into: `Calendar` and `Event`, an event's times as UTC instants plus its IANA zone, an all-day event as a date range with an exclusive end, and `EventKey`, the `UID` plus `RECURRENCE-ID` that identifies an event across sources.
An `Event` also carries its `EventKind` (single, series master, occurrence, or exception for a changed occurrence), the online-meeting flag and provider, the organizer's `allow_new_time_proposals` and `response_requested`, a create's `transaction_id`, each attendee's `proposed_time` (a `TimeSlot`), and its series rule in words; `Recurrence` is the structured rule (frequency, interval, weekdays, day of month or week index, month, first day of week, and a range ending on a date, after a count, or never), read from Graph's `patternedRecurrence` and from an invitation's `RRULE` (`Recurrence::from_rrule`), which gives the words both sources' cards print (PERSO-255).
`CalendarFeature` names what a backend serves beyond reading and answering, which `calendar_backend::features` lists per account without a network call and `calendar.list` reports per calendar.
`calendar_backend::calendar_features` drops `online-meeting` from a calendar whose `online_meeting_providers` lacks Teams (`Calendar::offers_teams`), read from Graph's `allowedOnlineMeetingProviders`, which is empty on a mailbox without a Teams licence.
Graph names zones the Windows way, which `mp-core/windows_zones.rs` maps to IANA through the CLDR table `scripts/gen-windows-zones.py` generates; a zone the table lacks is labelled UTC with the instants exact.

`src/calendar_backend/mod.rs` holds the `CalendarBackend` trait: `list_calendars`, `sync_window` (one calendar's events of the window from a token, expanded into occurrences), `respond` (accept, tentative or decline with a comment and the send-response choice), the writes of "Write seam" below, `free_busy` (one schedule per address of a query), `remember_series` and `event_for_message` (the server event an invitation mail stands for).
Its futures are `Send`, and `AccountBackend` is the closed set `backend_for` returns, dispatched statically.
The refused-login gate's EWS and CalDAV logins (`login_gate::Login::Ews` and `Login::Caldav`, `RejectedLogin::Ews` and `RejectedLogin::Caldav`) are reported by the `calendar:<name>` health check of an EWS or CalDAV account, not by `account:<name>`, which stays about the mail logins, and by `account.credentials`' `rejected_logins`; a sync the user starts (`Login::of_sync`), a `calendar.rebuild` (`login_gate::forget_calendar`) and a stored password end their hold.
Which backend serves an account is the `calendar_backend` setting (`graph`, `ews`, `caldav`, `none`), defaulting to `graph` on an `auth_method = "graph"` account and to `none` elsewhere, independent of the mail transport.
An `ews` account names its login in `[accounts.ews]` (`endpoint`, `username`, and `password_from`, the stored `imap` or `smtp` password), which `config::EwsLogin::of` checks without reading a secret, refusing a missing field or an endpoint that is no https URL by name (PERSO-256); `backend_for` reads the stored password then, refusing an account without one with the command that stores it.
The optional `delegate_calendars` lists the mailboxes whose calendar the account reads as a delegate (TUM's rooms), each checked to be a mail address and kept once whatever its case.
`fake.rs` is a server calendar in memory, which a daemon slice or CLI test arms through `MAILYPOPPINS_DAEMON_FAKE_CALENDAR`.

`src/calendar_backend/graph.rs` reads each calendar through `GET /me/calendars/{id}/calendarView/delta` over the window, falls back to the documented `GET /me/calendarView/delta` for the default calendar when that route answers 400 or 404, and to a plain `calendarView` read in full at every sync for any other calendar.
Every request sends `Prefer: IdType="ImmutableId"`; HTTP 410, `syncStateNotFound` and `resyncRequired` drop the delta link for a fresh baseline; an occurrence's `UID` is read once per series from its master and cached; a calendar whose ACL refuses the read fails on its own, and the account's other calendars still sync.
Both delta routes trim an `occurrence` to its id, `seriesMasterId`, `type`, `start` and `end`, and carry the full properties only on the series master in the same feed: an occurrence takes each property it lacks from its master (subject, all-day flag, zone, free/busy, sensitivity, people with their proposed times, own response, location, body, reminder, the online meeting with its link and provider, the organizer's proposal and answer flags, the transaction id, the series rule in words), the master being cached with the series, and the store re-derives a trimmed occurrence whenever a later sync brings its master, since Graph need not resend the occurrences of a renamed series.
An occurrence keeps its own kind from Graph's `type`, so a changed occurrence (`exception`) says so.
The series rule is read from the master's `patternedRecurrence` into a `Recurrence`, each pattern type reading only the fields it names, since Graph fills every field whatever the type (`dayOfMonth: 0`, `index: "first"` on a weekly rule, `endDate: "0001-01-01"` on an open range).
The HTTP layer is the `GraphFetch` seam over the mail client's `GraphClient`, so the paging, the fallbacks and the 410 handling are tested without a tenant.

`src/calendar_backend/ews.rs` is the EWS backend for on-premises Exchange (PERSO-256), which `backend_for` builds for `calendar_backend = "ews"` over the transport below, one per sync pass or write.
It reaches the server through the `EwsFetch` seam (`ews/fetch.rs`): one SOAP envelope naming `RequestServerVersion` `Exchange2013_SP1` out, the body of an HTTP 200 or 500 back, or a typed `EwsFetchError` (`LoginRefused`, `Status`, `Transport`); `EwsSession` holds a refused login, so no later call of the pass asks the server again, and `CalendarBackendError::LoginRefused` stops `calendar_sync::sync_account` at once, since TUM's directory locks an account after a run of refused logins.
`ews/http.rs` is the transport behind the seam, `EwsHttp`: it speaks HTTP/1.1 itself over one connection it holds (TCP, then TLS through `async-native-tls`), because NTLM authenticates a connection and a pooled client such as reqwest may send the type 3 on a connection that never saw its challenge, whose 401 would read as a refused password.
The login sends the envelope with the type 1, reads the 401's `WWW-Authenticate: NTLM` challenge, and sends the envelope again with the type 3 on the same connection; a 401 there is `LoginRefused`, held for every later call of the transport, a server that closes the connection after its challenge gets no type 3 anywhere, and one that offers no NTLM is a transport failure naming what it offers.
A logged-in connection is reused while it stood idle under 30 seconds, a 401 on it logging in again once on a new connection; each connect has a 15-second timeout and each call 120 seconds over every leg.
Every login goes through `login_gate` as `Login::Ews`, whose identity is the user without its `DOMAIN\` (the directory account), so it shares the row of the IMAP and SMTP logins of the same user and password: a refusal at either holds the other, on the gate's 2, 10 and 60 minute schedule, since TUM counts refusals per account whatever the protocol.
A held password is `LoginRefused` without a connection; a 401 to the type 3 is `Dial::refused`, an answer past it (a SOAP answer or fault) `Dial::accepted`, and once the type 3's write started every other outcome is `Dial::unanswered` (no answer by `LOGIN_DEADLINE` from the end of the TCP connect, a write cut off after the head that carries the password's proof, another status, a reset, the call's 120 s timeout cancelling the login), a step of the hold of a password refused before and nothing for one never refused; before the type 3 the dial is dropped and counts nothing.
`CalendarBackendError::LoginRefused` carries the gate's `EWS login failed: ...` and the sentence `login_gate::rejected_detail` builds, naming the EWS password and `mp config set-password` for the kind `password_from` names (kind-less when the account uses one password).
The answers are read on quick-xml into a small element tree (`calendar_backend/xml.rs`, which the CalDAV backend reads its answers with too) and converted in `ews/parse.rs`, where a SOAP fault or an error response message is the server's code and sentence and an answer cut short or missing its payload is an error, never an empty list.
The calendars are GetFolder's default `calendar` and FindFolder's `IPF.Appointment` folders, then the `calendar` folder of each `delegate_calendars` mailbox, read in one GetFolder through a `DistinguishedFolderId` with the mailbox, named by its address, kept by its folder id and read-only unless its `EffectiveRights` let the user create items.
A baseline pages `SyncFolderItems` from nothing for its `SyncState`, then reads the window through `FindItem` with a `CalendarView`, which expands each series into occurrences and exceptions and is read again in halves when the server cuts it, then `GetItem` on its items for the attendees and the body, and each series' master once through `RecurringMasterItemId`, which the occurrences hang from (`series_master_id`) and take their rule in words from.
An incremental sync pages `SyncFolderItems` on from the stored state, which names single events and series masters only: a deletion is a removal, a changed single event is read again and dropped when it left the window, and a changed master is read with its occurrences in the window, found in the `CalendarView` by the series' `UID` and re-sent whole (`resent_series`); `ErrorInvalidSyncStateData` starts a baseline.
An item keeps its ItemId when it turns from a single event into a series or back, so a changed master is also a removal (the store deletes removals before it writes the upserts and the series) and a changed single event is also a series re-sent with no occurrence.
Times come in UTC with the Windows zone in `StartTimeZoneId`, mapped through `windows_zones.rs`; an all-day event's UTC midnights are read back into its zone, or from `StartWallClock` when the table lacks the zone (`Customized Time Zone`).
`ews/write.rs` answers an invitation (`AcceptItem`, `TentativelyAcceptItem`, `DeclineItem` through `CreateItem`, `SendAndSaveCopy` or `SaveOnly`, a proposal as `ProposedStart` and `ProposedEnd`), creates (`CreateItem` with every field in the schema's order, `SendMeetingInvitations`, rooms as `Resources`), updates (one `UpdateItem` with a `SetItemField` or `DeleteItemField` per field, `AlwaysOverwrite`, an occurrence through its own ItemId), cancels (`CancelCalendarItem`, naming the meeting with the change key a GetItem reads first, which Exchange requires there and nowhere else mp writes), deletes (`DeleteItem` into Deleted Items, telling nobody) and dismisses or snoozes a reminder (`PerformReminderAction`, named with the change key too, since the server answers one without it with success and changes nothing, and an answer whose `UpdatedItemIds` is empty is a failure the daemon logs), and reads a created or updated item back into `Written`.
EWS has no transaction id: a create stamps its own as the extended property `MailypoppinsTransactionId` (`PublicStrings`), every GetItem reads it into `Event::transaction_id` so the store finds the event as it finds a Graph one, and a create first looks for an item carrying it (FindItem on the property), updating that one with its fields instead of making a second.
Times go out as UTC instants with the zone's Windows id from `windows_zones.rs`; a zone with no Windows id, a yearly rule with an interval and an online meeting are refused with a sentence before any request.
`ews/freebusy.rs` reads `GetUserAvailability`, asked in UTC, into one schedule per address, and `event_for_message` finds a meeting mail by its Message-ID and answers its `AssociatedCalendarItemId`.
Its `FEATURES` are `write`, `propose-time`, `free-busy` and `server-reminders`; every write and the free/busy request are built from Microsoft's schema documentation, since the read-only spike sent none, and each kind ran once against TUM's server on 2026-11-18, whose differing answers are the fixtures the change-key, UTC-zone, per-folder FindItem and working-elsewhere tests read.

`src/calendar_backend/caldav.rs` is the CalDAV backend (PERSO-257), which `backend_for` builds for `calendar_backend = "caldav"` from `[accounts.caldav]` (`url`, `username`, `password_from`, checked by `config::CaldavLogin::of`).
It is generic: it reads what a server advertises rather than one product's paths, and was built against OVH Zimbra, whose sanitised answers are `tests/fixtures/caldav/`.
It reaches the server through the `DavFetch` seam (`caldav/dav.rs`): one `DavRequest` out, the `DavResponse` back whatever its status, or `DavFetchError` (`LoginRefused`, `Transport`); `DavSession` holds a refused login for the rest of the pass, as `EwsSession` does.
`caldav/http.rs` is the transport, `DavHttp`, on reqwest with HTTP Basic: every request carries the password, so every request goes through `login_gate` as `Login::Caldav`, keyed by the user name like the IMAP login, a 401 being `Dial::refused` unless its `WWW-Authenticate` challenges offer no Basic (a Digest-only server, a failure of its own and `Dial::unanswered`, so it never holds a password an IMAP login may share), any other answer `Dial::accepted`, and a failure once the request may have reached the server `Dial::unanswered`; the password goes over `https`, or over plain `http` to a loopback host (a Radicale or a DavMail on this machine, `config::is_loopback_host`), which `CaldavLogin::of` checks too; it follows redirects itself, keeping the method and the body, and only on the host the login names and over a scheme that host may take, so the password never goes elsewhere.
Discovery is a `PROPFIND` of the configured URL, then of `/.well-known/caldav`, for `current-user-principal` and `calendar-home-set`, then of the principal for its home, its schedule outbox and its `calendar-user-address-set`, which says who the user is (`event::Me`); the `DAV` headers say whether the server schedules (`calendar-auto-schedule`, RFC 6638). A calendar home on another host than the configured URL's (iCloud's partitions) is refused with that host and the URL to configure, since the password goes to the configured host only.
The calendars are the home's collections of `resourcetype` `calendar` that hold `VEVENT`s, editable unless `current-user-privilege-set` lacks a write privilege, the default one being the one `schedule-default-calendar-URL` names, else the first.
A resource is read as a lossless content-line tree (`caldav/ical.rs`: escapes and parameter quotes kept, lines folded at 75 octets), because icalendar's parser unescapes text and drops quotes when it writes back, and a write sends back the server's own copy with the change in it.
`caldav/event.rs` turns a `VCALENDAR` into neutral events: the server does not expand a series, so the window's occurrences come from the rrule crate (`RRULE`, its `UNTIL` read in the series' zone), the `RDATE`s and `DTSTART` added, the `EXDATE`s taken out and each overridden occurrence replaced by its `RECURRENCE-ID` override; an event is named by its resource's path and an occurrence by that path, `#` and its original start in UTC (`split_id`), the reminder is the first `VALARM` before the start, and the free/busy Outlook's busy status or `TRANSP`.
A sync first reads the calendar's ctag and sync token: a baseline is one `calendar-query` over the window with the data, an unmoved ctag reads nothing more, a server listing `sync-collection` in `supported-report-set` is followed by its token (RFC 6578; an answer cut short with a 507 keeps no ctag in the token, so the next sync goes on from its token, and one refused falls back to a baseline), and any other (Zimbra refuses `sync-collection` with 403) lists the window's etags and compares them with the token's (the token is the backend's JSON); only changed resources are read, through `calendar-multiget`, each removed first so a single event turned series, or the reverse, leaves nothing.
`caldav/write.rs` changes a resource in place: a new event in its zone with a `VTIMEZONE` built from the IANA rules, the master or an occurrence's override (made from the master when there is none), an organizer's change raising `SEQUENCE` unless it changes only the reminder or the show-as, which are each copy's own (`EventPatch::only_own_copy`), so such a change tells nobody, owes no mail on a server that does not schedule and is not refused there to an account without SMTP, a series change reaching each override in the fields it still shares with the master, a series' exceptions (`EXDATE`s and overrides) kept by a new end, moved with a start moved within its day under the same rule (`write::Carry`), an override still at its occurrence's time following it, and dropped by a new rule or a start on another day, an occurrence taken out by an `EXDATE`, a cancel's comment written into the event or the occurrence's existing override and nothing else (the CANCEL the server builds on the removal carries it; `STATUS:CANCELLED` made Zimbra drop the event silently; an occurrence without an override is refused the comment, since making one mails the attendees an update first), and an answer as the user's `PARTSTAT` with `COMMENT` on the occurrence's override or, for the series, on every event of the resource, `SCHEDULE-AGENT=CLIENT` on each `ORGANIZER` it reaches when no reply is to go and taken off again when one is.
Every write reads the resource with its etag and puts it back with `If-Match`, read again once on a 412; a create puts `<transaction id>.ics`, each byte outside `[A-Za-z0-9.-]` escaped as `_` and two hex digits (`write::resource_name`, so two ids never share a resource), with `If-None-Match: *` and stamps `X-MAILYPOPPINS-TRANSACTION`, so a retry writes to the same resource: Zimbra ignores the header and writes the same event over itself, and a server that honours it answers 412, after which the retry adopts the event if it carries its transaction id.
A delete sends `Schedule-Reply: F`, with the `DELETE` of the resource or the `PUT` of an occurrence's `EXDATE`, which raises the `SEQUENCE` of a copy the user organizes only, an attendee's copy keeping the organizer's, and on a server that schedules refuses a meeting the user organizes, whose removal the server sends the attendees as a cancellation whatever the request asks (RFC 6638 3.2.1.3, Zimbra 2026-11-29); free/busy is one `VFREEBUSY` request to the schedule outbox; `event_for_message` takes the `UID` of the stored invitation, with its `RECURRENCE-ID` for a mail about one occurrence (`caldav::invite_key`, from `calendar_sync::invite_server_key`), finds the resource by a `calendar-query` on `UID` (D8) and links the mail to the occurrence it names, or to the only occurrence of a resource that holds overrides alone, as Graph and EWS do.
Its `FEATURES` are `write` and `free-busy`, the latter left out of the calendars of a principal that names no schedule outbox (`Calendar::offers_free_busy`, stored with the calendar row, which `calendar_features` and `calendar.freebusy` read): a CalDAV account keeps its reminders in mp, makes no online meeting, and proposes no new time, since no server it was checked against honours an iTIP `COUNTER`.
On a server that does not schedule (Radicale), mp does the scheduling the server would do (PERSO-348).
A write that would tell somebody owes the message (`OwedItip`, `CalendarBackend::take_owed`), built by `caldav/itip.rs` from the resource as written: an invitation or update is the resource under `METHOD:REQUEST` less its alarms, `X-MAILYPOPPINS-TRANSACTION` and `SCHEDULE-*` parameters (an occurrence's change its override alone), and a cancellation, the uninvitation of the attendees a change drops and a reply come from the invitation mails' builders (`invite::cancel_message`, `invite::uninvite_message`, `invite::build_reply_ics`); a cancel takes the occurrence out with an `EXDATE`, or deletes the resource, before it owes the `CANCEL` at the `SEQUENCE` after the change, the comment in the message.
The daemon mails what is owed once the server holds the write (`daemon::methods::calendar::mail_owed`), through the account's SMTP and the durable outbox, past the operation's commit point, and settles the write with who took it and who did not (`refused`, `queued`, `parked`); a create's invitation goes out under its transaction id as the outbox row's draft key (`calendar_backend::invitation_key`, `calendar-create:<id>`), so a retry that adopts the resource, or finds the event in the cache, reads what became of it from that row recipient by recipient (`outbox::newest_for_draft`, `row_reached`) and sends nothing twice; with no such row it creates the event again, which adopts it and owes the invitation anew. A retry on a Graph or EWS account, whose server schedules, settles from the cache without signing in, as the configuration tells that (`choose_backend`).
What a write owes is mailed before a failure of the backend after the write is passed on (a read-back `GET` that fails after its `PUT`), and whether mp mails for the server is a flag of what was mailed (`Mailed::by_mp`), so no result falls back to "every attendee was told" for a server that does not schedule.
An account without an SMTP server is refused such a write before it is made, with a sentence naming the missing `[accounts.smtp]`.
The messages that come by mail are brought into the calendar on each tick (`calendar_sync::apply_mailed_itip`, behind `CalendarBackend::leaves_scheduling`): an attendee's reply onto the organizer's copy (`write::take_reply`, the `PARTSTAT` of the series or of the occurrence's override, a reply older than the copy's `SEQUENCE` ignored), an organizer's update or cancellation onto the attendee's copy (`write::take_organizer_change`, the message's events in place of the copy's with the user's alarms kept, or `STATUS:CANCELLED`), each only while the cache says it would change something and once per mail per daemon run, a refusal asking again cannot change (a 4xx other than 401, 408, 412 and 429, as a read-only calendar's 403: `CalendarBackendError::is_permanent`) counting as handled and logged once.
Only a mail its sender speaks for is brought in, by what the copy on the server says, never by what the message claims: its `From` names one address alone (`calendar_sync::sole_sender`), a reply comes from the attendee it answers for, and an organizer's message names the copy's `ORGANIZER` and comes from that organizer or from the address the copy's `ORGANIZER` names as its `SENT-BY` (`calendar_sync::organizer_mismatch`, against the cached copies, and `write::take_organizer_change` again against the resource it rewrites, the sender passed down as `apply_organizer_change`'s and `apply_reply`'s argument), case-insensitively; a `SENT-BY` only the message names counts for nothing, as anybody can write one, and the cached copy keeps its organizer's `SENT-BY` (`Person::sent_by`, which the wire leaves out).
A mail in the Junk or the Trash folder, or from anybody else, writes nothing to the server, stays an `imip:` row and is logged once; a message is read from its series' master wherever it lists it, a change of the whole series, else from its first event, a change of that occurrence alone, as `calendar::parse_ics` reads every invitation payload and `invite::reply_context_from_ics` answers one; of a message only the events of that event's `UID` and `ORGANIZER` come in, and of an occurrence's change only its override; and the newest message competes per event, occurrence and speaker, the replying attendee or the organizer an update or cancellation names (`calendar_sync::ItipSlot`), so a message naming another organizer never holds the genuine one back.
The fold that shows the `imip:` rows never checks the sender, since a mailing list or a calendar service that rewrites `From` must not hide an invitation.
`calendar_view::view` shows an invitation mail whose `SEQUENCE` is above every server copy's in place of those copies (`Event::sequence`, read from CalDAV resources and invitation mails) only while every copy of its key names a `SEQUENCE` and the same organizer and sits in a shown calendar whose server leaves scheduling to the client (`Calendar::leaves_scheduling`, a column of the calendar rows, `NULL` read as scheduling), the mail passes the sender rules of the pass that would bring it in (received outside the Junk and the Trash folder, its `From` naming that organizer, or the copies' `SENT-BY`, alone, its `ORGANIZER` theirs: `calendar_sync::mail_sender` and `calendar_sync::organizer_mismatch`, shared with `apply_mailed_itip`), so a forged or spam `REQUEST` never hides the server's copy, and the invitation mails are shown; a server that schedules (Zimbra) brings the update in itself, so its copy wins even before the tick's sync or while syncs fail, Graph and EWS name no `SEQUENCE`, and a hidden calendar keeps its key, so the mail never brings its event back.

### Store tables

`src/store/calendar.rs` keeps a disposable cache of the rolling window, one month back and twelve months ahead, in seven additive tables of the account's store: `calendars` (as the server last listed them, in its order, each with its online-meeting services as JSON in `online_meeting_providers`, a row an older build wrote offering none until the next sync rewrites it), `calendar_prefs` (the local visibility, a calendar with no row being visible), `calendar_events` (one row per occurrence, the serialised `Event` beside the columns a range query filters on), `calendar_sync` (each calendar's token with the window it was minted for, the last baseline and the read path), `calendar_series` (what a backend resolved about a series: its `UID`, its rule as JSON in `recurrence_json` (an older store also has an unread `recurrence` column), its zone, and the master itself as an `Event`, whose details a trimmed occurrence shows; the occurrence's row is marked `inherits`) `calendar_invite_events` (the server event an invitation mail stands for, a mail standing for none included) and `calendar_removed_events` (each event mp's own cancel or delete removed in the last seven days, with who the cancel told, so a retry of the same call counts as done; a record of mp's writes, which a calendar rebuild keeps).
Dropping the cache is a `DELETE` of every table but `calendar_prefs`, so a hidden calendar stays hidden across `calendar.rebuild`, and the schema-version rebuild of the whole store carries the preferences over (`store/rebuild.rs`).

### Sync

`src/calendar_sync.rs` syncs one account: it lists the calendars, stores them, and syncs each calendar's window from its stored token.
A token is passed only while it is good for the window, since a Graph delta link is bound to the window its first request named, so a moved window or a baseline older than a day starts a fresh baseline.
A store stamped with another `MODEL_VERSION` (`src/store/calendar.rs`, in `meta` as `calendar_model_version`) drops every calendar's token on open, so its next sync is a baseline that reads every event and series master again.
A backend that starts reading a field from the server bumps `MODEL_VERSION`, since a delta sync leaves the rows an older build wrote without it until their event changes.
The daemon runs `poll_account` after the mail pass of every tick and `sync_account` right after an answer or a write to an event, both under `account_lock`, the per-account lock `calendar.rebuild` takes too, so two syncs never run one account from the same token.
A sync publishes `calendar.changed` only when it moved the cached rows, so a calendar read in full every tick stays quiet; a sign-in without the calendar scope is skipped quietly there, since the health check already prompts.

### The merged view

`src/calendar_view.rs` serves `calendar.view` and `event.get`, the latter with the series of an occurrence from `calendar_series`.
The server events come from the cache and the invitation mails from the iMIP agenda (`src/agenda.rs`), each converted into an `Event` under the virtual calendar `imip` with the mail as its source (`imip:<row_id>`).
An invitation mail whose `EventKey` a cached server event of the accounts in view carries is dropped, wherever the server copy sits in time and whether or not its calendar is shown, so hiding a calendar never brings the mail's copy back; server events are never deduplicated against one another, and a server series' occurrences replace its invitation mail.
Visibility is filtered here, from `calendar_prefs`, for server calendars and `imip` alike.

### Respond routing

`event.respond` (`src/daemon/methods/calendar.rs`) routes on the event id.
A server event is answered through the account's backend, Graph's `accept`, `tentativelyAccept` or `decline` with the comment and `sendResponse`, and the account's calendar is synced at once.
A comment with `send_response: false` is refused before the backend is reached, since Graph answers that pair with HTTP 400 and an answer nobody is told of has no reader for it.
An invitation mail's event (`imip:<row_id>`) is answered with the iMIP reply `calendar.rsvp` sends, over SMTP through the durable outbox, the comment following the reply's body; `send_response: false` is refused there, because the iMIP path reads the user's answer back from the reply mail it sent.
`message.invite` names an invitation mail's server event (`event_id`) on an account with a backend, so the reader's invitation card answers the server event in its place.
The CLI's `mp event respond`, on an event or on its invitation mail, the TUI's respond overlay and the desktop app's event card all answer through `event.respond`; `calendar.rsvp` stays as the iMIP path's own address.

### Creating events

`event.create` (`src/daemon/methods/calendar.rs`) resolves what a client typed into an `EventInput` before an operation exists (`calendar_write::resolve_input`): the times in the forms `send.invite` reads (`invite::resolve_span_in`, a wall-clock time read in the event's zone), the attendees with their roles, and the zone, which places an all-day event's midnights.
It refuses an account without a backend, a sign-in without the calendar scope, an input typed wrong, a calendar the cache does not list or may not write to, and a Teams meeting on a calendar without `online-meeting`, since Graph drops `isOnlineMeeting: true` there without a word, and picks the account's default calendar when the client names none.
It answers the operation id with the create's `transaction_id`, the client's or one it mints, so a client whose operation vanished retries with the same id.
The operation settles with a cached event carrying that transaction id without calling the server when the event matches the input (`EventInput::matches`), and patches it with `EventInput::as_patch` through `update_event` when the retry changed it, else posts the event and writes the server's answer into the cache under `account_lock` before the immediate sync and `calendar.changed`.
A `recurrence` makes a series: `calendar_write::resolve_recurrence` fills what the pattern leaves out from the event's first day (the weekday of a weekly rule, the day or the weekday of a monthly one, the month of a yearly one), the server answers with the master, which goes into `calendar_series` (`store::calendar::upsert_series`), and the sync right after brings its occurrences; a retried create finds the series by its master's transaction id (`series_by_transaction`) and compares its rule too (`EventInput::matches_rule`), an occurrence, which inherits the master's transaction id, never standing for a single event's.
The CLI's `mp event create`, the TUI's event form (`n` in the Calendar view) and the desktop app's event form all create through `event.create`.

### Changing events

`event.update`, `event.cancel` and `event.delete` (`src/daemon/methods/calendar.rs`) address a server event the cache holds, or a series master the series cache holds, read with its calendar before an operation exists (`addressed_event`).
An occurrence's id names its `scope` (`calendar_write::EventScope`): `occurrence` writes to the occurrence, `series` to its master from `calendar_series`, the change read against the master's own values; a master's id is the series, and a single event takes none.
An update resolves what the client typed into an `EventPatch` against the cached event (`calendar_write::resolve_patch`): a new start keeps the event's length, an end alone keeps its start, and the times are read in the event's own zone unless the client names another.
Every refusal comes before the operation: an invitation mail's event, an occurrence without a scope or a scope that does not fit the event, a series whose master the series cache lacks, a new rule outside the series scope, a read-only calendar, an attendee's change beyond the reminder and show-as the server keeps on their copy, a Teams link turned off or added where the calendar offers none, a new description on a Teams meeting, whose join details Graph would drop, a cancel of an event the user does not organize or that invites nobody, and a delete of a live meeting.
A cancel always tells the attendees and a delete never does, so the button the user presses says whether people get mail.
The operation sends the change, then writes the server's answer through under `account_lock` (the updated event upserted, the cancelled or deleted one removed with `store::calendar::remove_event`) before the immediate sync and `calendar.changed`; nothing touches the cache before the server answers.
Graph's delta re-sends a series' occurrences after a change to its master and never names an occurrence that left it (`.agents/research/2026-11-04-graph-recurrence-probes.md`), so a series' write-through does what the delta does not say: a cancelled or deleted series leaves the cache with every occurrence and its series row (`store::calendar::remove_series`), and an updated series goes into `calendar_series` with its calendar's sync state dropped (`forget_sync_state`), so the sync right after it is a baseline of that calendar's window, which brings the occurrences the change moved, reset or ended.
The CLI's `mp event update|cancel|delete`, the TUI's `E` and `D` and the desktop app's Edit and Cancel meeting or Delete all go through these three methods.

### Write seam

`CalendarBackend` has six write methods (PERSO-255): `create_event`, `update_event`, `cancel_event`, `delete_event`, `dismiss_reminder` and `snooze_reminder`; `event.create` calls the first, and the second for a retry whose fields changed; `event.update`, `event.cancel` and `event.delete` call the next three, and the reminder commands the last two.
`mp-core/calendar_write.rs` holds what a write sends, in the model's terms: `EventInput` for a new event (an `EventTime`, the IANA zone an all-day time's midnights fall in, attendees with their role, the Teams flag, a reminder that is absent for the mailbox default and `null` for none, and a series' `Recurrence`) and `EventPatch` for a change, a new rule among its keys, where an absent key stays, a present one changes and `null` clears a location, a description or a reminder.
A create or an update answers `Written`: the event as the server holds it, an occurrence carrying its series' `UID`, or the series for a write to a series master.

`src/calendar_backend/graph/write.rs` sends `POST /me/calendars/{id}/events` with the `transactionId` (a changed repeat of a create, which Graph answers with 400 `ErrorDuplicateTransactionId` and the first event's id in `@event.existingEventId`, patches that event to match the create, clearing what it left out), `PATCH /me/events/{id}` with only the fields the patch names (on an occurrence's own id or a series master's, Graph's `ErrorOccurrenceCrossingBoundary` worded as `write::CROSSING_REFUSAL`), a rule as Graph's `patternedRecurrence` of its type with the range's `recurrenceTimeZone`, without which a recurrence patch resets the zone to UTC, `POST /me/events/{id}/cancel` with the comment, `DELETE /me/events/{id}`, and `dismissReminder` with `{}` (Exchange answers an empty POST, which goes out without a `Content-Length`, with HTTP 411) and `snoozeReminder` with the new time on the event.
`GraphFetch` has `get`, `post`, `patch` and `delete`, and all four send `Prefer: IdType="ImmutableId"`, which a test pins on the production requests.
A timed event goes out as its wall time plus the Windows name of its zone, which `windows_zones::iana_to_windows_zone` reads from a second generated table, `IANA_ZONES`.
That table maps every IANA zone CLDR lists under a Windows zone for any territory, so `Europe/Vienna` and `America/Toronto` resolve beside each zone's territory 001 entry.
It also maps every alias CLDR's `bcp47/timezone.xml` gives such a zone, so the current spellings (`Asia/Kolkata`, `Europe/Kyiv`) resolve where CLDR lists the legacy ones (`Asia/Calcutta`, `Europe/Kiev`).
A zone neither lists (`Antarctica/Troll`) goes out as UTC with the instants exact.
An all-day event goes out as its midnights under the Windows name of the write's zone, the host's when the write names none.
Graph keeps the dates either way, but midnights sent as UTC are 01:00 to 01:00 for a Berlin user, and a range query or free/busy read sees them spill into the next day.
A cancel, a delete, a dismiss or a snooze of an event Graph answers 404 for counts as done; an update of one fails.
A retried cancel or delete of an event the same call already took out of the cache settles from `calendar_removed_events` without reaching Graph, and an id the cache never held is still refused, so a typo does not report success.
Graph keeps an online meeting online and ignores `isOnlineMeeting: false`, so the backend sends only `true` (with `teamsForBusiness`) and drops `online_meeting: false` from a patch; the daemon's `event.update` refuses `online_meeting: false` on a Teams meeting, so the user is told the link stays rather than seeing the change accepted and not applied.
The fake applies every write to its events, keeps a Teams link once it has provisioned one, answers a repeated transaction id with the event the first create made (patched with the repeat's fields when they changed), and records each write, appending it to `write_log` when the spec names one.
The daemon keeps one fake per account for the life of its process (`FakeCalendarBackend::armed`), so an event a write made is still there at the next sync.

### Free/busy

`calendar.freebusy` (`src/daemon/methods/freebusy.rs`, PERSO-255) asks a backend when people and rooms are busy, for the event forms while the user picks a time and for `mp calendar freebusy`.
`mp-core/calendar_freebusy.rs` resolves the params into a `FreeBusyQuery` before an operation exists: the range as UTC instants (a bare date its midnight in the query's zone, an end date the last day included), the slot length, and the addresses with the account's own (`AccountConfig::own_address`) first and each other once, so the user's row covers the calendars a client has hidden; it refuses Graph's limits (slots of 5 to 1440 minutes no longer than the range, and a range of more than 61 days) and more than 20 addresses before any call.
The range is counted in calendar days of the query's zone, so a day the clocks change on is one day whether it lasts 23 or 25 hours; Graph counts its 62 days on the UTC instants the request carries, which 62 calendar days across the autumn change exceed by an hour, and the day of margin keeps every range mp accepts inside Graph's.
A backend answers one `Schedule` per address in that order: the view, one digit per slot as Graph's `availabilityView` spells it, the blocks that are not free, or an `error` for an address the server cannot read, which leaves the other schedules standing.
`src/calendar_backend/graph/freebusy.rs` posts to `/me/calendar/getSchedule` with the range as UTC wall times and matches each `scheduleInformation` to its address without case; Graph answers the blocks in UTC whatever zone the request named, an address outside the tenant or unknown to it with `responseCode` 5016, and a range of 63 days with `ErrorTimeIntervalTooBig`.
The fake answers the blocks its spec's `free_busy` names, computing the view from them (`Schedule::from_items`), and no free/busy for any other address.
The operation is `ClientScoped` and writes nothing, so it takes no account lock and abandons the server call when its token shuts, a form that closed or a client that went taking its query with it.
It is offered where `calendar.list` lists `free-busy`, which `graph::FEATURES` names on every Graph calendar; an account without a backend and a backend without the feature are refused.
The TUI form (`clients/tui/src/app/availability.rs`) and the desktop form (`AvailabilityGrid.tsx`) ask for the day of the form's start in the form's zone at 30-minute slots, once the day and the addresses have stood still for 500 ms, show 07:00 to 20:00 with the chosen time marked (and on an edit form the time the event holds now, so the organizer's own busy block reads as the event), and drop an answer for a query the form no longer names; the desktop's `calendar_freebusy` command blocks on the settle (`SessionHandle::await_operation`).

### Reminders

The daemon reminds of the cached server events (PERSO-255); a client computes nothing, so the CLI, the TUI and the desktop app list, dismiss and snooze through the same three calls.
`src/daemon/reminders.rs` holds the computation and the task: an event's due minute is its start minus its `reminder` minutes, a cancelled, declined or hidden event and one without a reminder never remind, and a reminder fires once at its minute, or once at start-up when it fell due while the daemon was down and its event has not ended.
The task sleeps until the next due minute or snooze end, at most a minute, and the canonical state wakes it at every `calendar.changed` it publishes (`CanonicalState::attach_reminders`), so every writer of the cache moves the reminders without knowing of them.
`src/store/reminders.rs` records per account and event what fired, was dismissed or is snoozed, for the due minute it fired at, in `calendar_reminders`; the table is not part of the disposable cache, so `calendar.rebuild` keeps it and a schema-version store rebuild carries it over (`src/store/rebuild.rs`), and a row goes once its event has ended.
A firing is `calendar.reminder` to every client, naming the presenter `CanonicalState::presenter` elects among the bootstrapped connections: the most recently bootstrapped desktop app, else the most recently bootstrapped TUI, else none.
The reminder carries that connection's id (`presenter_connection`, the `connection` its `state.bootstrap` answered) and its kind (`presenter`).
Only the client on that connection raises a system notification, so two TUIs, or a desktop app and a TUI, open side by side notify once, and every client shows the reminder in its own window.
`calendar.dismiss_reminder` and `calendar.snooze_reminder` (`src/daemon/methods/reminder.rs`) record locally first, publish `calendar.reminders_changed`, and then, on a backend whose features list `server-reminders`, send the decision to the server after the answer, so Outlook on the user's other devices stops reminding too; a server failure leaves the local record standing.
A dismissal in Outlook turns the event's reminder off, which the next sync reads, so the reminder leaves mp's list as well; a snooze in Outlook does not reach mp.

### Calendar scope prompt

`Calendars.ReadWrite` is in `GRAPH_SCOPES`, and `oauth2::scopes_for` asks for it only on an account whose calendar is Graph's.
The token cache records the scopes Entra granted; a cache written before PERSO-200 records none and counts as lacking the scope.
A refresh whose scopes Entra refuses is retried once without the calendar scope, so mail keeps working on a tenant that has not consented, and only a scope refusal is retried that way.
A Graph calendar account whose token lacks the scope reports it as `missing_scopes` in the existing `account.credentials` answer and as a `calendar:<name>` health check with the line `calendar needs a re-login (mp config oauth2-login -A <name>)`; `event.respond`, `event.create`, `event.update`, `event.cancel` and `event.delete` refuse with the same prompt as a `-32603` with `{account, missing_scopes}` without reaching the server, and `calendar.rebuild` reports it as its server resync's error.
No new method carries the prompt: `mp config show` prints the line, the desktop Settings view says the account needs a new sign-in, and the TUI shows a banner over the Calendar view, asking `account.credentials` again on `calendar.changed` and on an account's ready so the banner leaves after a sign-in; `config.oauth2_login` re-evaluates the health check once a sign-in succeeds.

## Module map

| File | Responsibility |
|------|---------------|
| `mp-core/types.rs` | Shared types: `EmailStatus` (the three draft states), `MessageFlags` (the received-mail status axis: seen, answered, forwarded), `MailboxRole` (the store's mailbox key), `EmailFrontmatter`, `EmailDraft`, `EventFrontmatter`, `collapse_hyphens` |
| `mp-core/config.rs` | Config loading (`~/.config/mailypoppins/config.toml`), `config_dir` + the one-time #0022 legacy move, secrets-backend dispatch, data dir helpers (`mailypoppins_data_dir`, `account_dir`, `store_path`, `blobs_dir`, `drafts_dir`, `tokens_dir`, `logs_dir`, `contacts_cache_path`), legacy-config rejection, logging init |
| `mp-core/signatures.rs` | App-managed signature files (#0107): one Markdown file per signature at `config_dir()/signatures/<name>.md`, the file stem being both key and display name. Name validation, list/read/write/create/rename/delete, the per-account default via `app_state`, and `migrate_config_signatures`, the one-time copy out of the legacy `[accounts.*.signatures]` tables. |
| `mp-core/app_state.rs` | App-owned state that is not user-edited config (#0107): `<data_dir>/state.json`, pretty-printed JSON, load/save modelled on `contacts::cache`. Holds the per-account default signature; a missing or corrupt file means "nothing recorded" and is never fatal. |
| `mp-core/secrets.rs` | Machine-bound encrypted secrets store (ChaCha20-Poly1305 + HKDF-SHA256). `SecretsBackend` trait with `EncryptedFileBackend` (default) and `KeyringBackend` (opt-in). See [secrets.md](secrets.md). |
| `mp-core/oauth2.rs` | OAuth2 device-code flow of a Graph account, encrypted token cache at `tokens_dir()/<account>.enc` with the granted scopes, refresh with its mail-only retry on a scope refusal, `GRAPH_SCOPES`, `scopes_for` and the calendar re-login prompt (PERSO-200); every request to the identity platform gives up after 30 s without a connection or 60 s in all, since a refresh runs inside the account's turn (PERSO-394). |
| `src/ingest.rs` | The receive-path writer: fetched message to one `messages` row plus blobs, FTS maintenance, cursors, `prune_vanished`, `apply_seen_flags`, `graph_uid` |
| `mp-core/search.rs` | The unified search grammar (#0086a): one parser (`parse`) to one AST (`Query`/`Clause`/`Term`, plus the `in:`/`message-id:` directives), the CLI-flag builder (`from_cli`), and four renderers (`to_imap` with a `has:attachment` post-filter split, `to_gmail`/`to_gmail_search_command` for `X-GM-RAW`, both sending a non-ASCII value as a UTF-8 literal under `CHARSET UTF-8`, `to_graph` for one Graph request, a KQL `$search` or the Message-ID `$filter`, never both, `to_fts` for the local word index and `to_fts_substring` for both local indexes, PERSO-276). Malformed queries return a caret-pointed `ParseError`. `fts_expression` survives as a thin renderer wrapper. `mp-core/imap_query.rs` beside it holds the three pure IMAP string helpers it shares with `imap_client::search` (`normalize_message_id`, `bracketed_message_id`, `parse_date_to_imap`). |
| `mp-core/selector.rs` + `src/selector.rs` | The `mp://account/mailbox/key` grammar: parse, resolve, format. Namespace fixed by the command, never sniffed. Split at the resolvers: the grammar is in `mp-core`, the two indexed lookups stay beside the store. |
| `src/dump.rs` | `mp util dump-mailbox`: path-free NDJSON envelope dump of the store, the parity harness for the data-layer rewrite |
| `src/read_cmd.rs` | `mp mail show`, `mp mail list` (#0062) and the `mp mail search --local` listing (#0043): the human read surface over `store::read` and `store::search`, offline, rendering to a `String` so the layout is testable. Not the dump: that is an oracle with a pinned record shape. It also holds what `mp mail search`'s server leg prints around the daemon's hits (`server_search_lines`, the `--json` record of a hit), decided from the `message.search_server` settle. |
| `src/draft_cmd.rs` | Rendering for the draft slice (P4-U6): the bytes `mp draft list`, `mp draft validate` and the bare-selector dry run print, built from the daemon's `mp_protocol::draft` answers, listings to stdout and skip/collision warnings to stderr |
| `src/cutover.rs` | `mp util cutover` (#0040): the end of the file-era transition. Mints an `id:` into any draft that has none (the one-time draft "import"; the drafts directory never moved) and reports the dead file-era mailbox directories. Deletes nothing, by design. |
| `mp-core/reconcile.rs` + `src/reconcile.rs` | iMIP invite reconciliation, folded over the rows at display time and never persisted: attendee `PARTSTAT`s (#0030) and, since #0031, the `(UID, RECURRENCE-ID)` cancellation/version fold (`fold_status`) that marks an event cancelled, superseded, or missing individual occurrences. Split at the readers: the fold is in `mp-core`, the three functions that open a store and read blobs stay. |
| `src/agenda.rs` | The local agenda (#0034): one row per `(UID, RECURRENCE-ID)` over the account's invite rows, deduped by `(sequence, dtstamp, is_organizer, mailbox, uid)`, sorted by start with undated last, answered as `mp_protocol::calendar::AgendaEvent`. It is what `calendar.view` turns into the invitation mails' events, which the TUI's Calendar view reads since PERSO-200; it was `tui::app::calendar_view` until #0126 (P5-U10c-I2). |
| `mp-core/parse.rs` | RFC822 parsing, attachment extraction and sanitisation, `inline_images` and `embed_inline_images` (the `cid:`-referenced image parts, inlined as `data:` URIs for the browser view and the `.html` companion; the in-pane rendering they were written for was retired by #0109), `open_file_with_system()`, `materialisation_dir()`, `stable_attachments_dir()`, `ensure_utf8_charset()` |
| `mp-core/draft.rs` + `src/draft.rs` | Draft parsing and validation, reply and forward creation, status transitions. Split at what needs an index, a row or an outbox record: the file format is in `mp-core`, `new_draft_skeleton`, `source_from_row`, `create_draft_from_source`, `settle_sent_draft` and `delete_indexed_draft` stay. |
| `mp-core/addresses.rs` | RFC 5322 address strings: `split_addresses`, `normalize_address_for_smtp`, `quote_display_name`, `format_recipient`. Out of `send` in P5-U10b, which re-exports them, because `draft`'s validation reads them and wants no transport. |
| `src/send.rs` | `markdown_to_html`, message building, `send_draft` + `SendContext`, per-recipient submission, `DurableSend`, `resume_outbox` |
| `src/send/graph_submit.rs` | The Graph submission: the plan (one MIME `sendMail`, or a draft with attachments added separately), the staged send behind the `GraphSendApi` seam, and the resume that settles a Graph `pending_send` row against the mailbox |
| `src/outbox.rs` | The durable send state machine and its blob refcounting |
| `src/voice_snapshot.rs` | Draft snapshots for the voice lane: `record_created` (the daemon's draft-creating methods), `record_sent` (both send paths, before the settle), the 90-day prune; best effort, never blocking a draft or a send (see "Data and config layout") |
| `src/draft_mirror/` | The server drafts mirror (#0143): the policy (`mirror_enabled`, `approval_travels`, `file_hash`, the Drafts folder from the catalogue, the 30-day prune of `drafts/.retired/`), `folder.rs` (the `DraftsFolder` seam, its IMAP implementation over the pool and the test fake), `graph_folder.rs` (the Graph implementation over `graph::drafts`, keyed by `graph_draft_versions`, and the fake Graph mailbox), `push.rs` (the queued push and delete, and `enqueue_owed`, which every drain point runs), `reconcile.rs` (the pass after every sync: pull, conflict copy, retire, the recovery of a lost row, the import of a draft mp pushed elsewhere, the promotion of a conflict copy whose original went) |
| `src/ops.rs` | `ServerOp` (the remote half of a mutation) and its IMAP/Graph execution seam `run_op`, at library layer so the durable queue and the CLI can drive it without depending on `tui/` |
| `src/pending_ops.rs` | The durable mutation queue (#0039): atomic local-write-plus-enqueue, the drain with backoff and per-kind rollback, crash-replay, `resume_account` (sync-tick drain) and `run_and_settle` (the CLI's synchronous single-op path) |
| `src/engine_lock.rs` | One engine per account across processes (#0061): a non-blocking `flock` on `<account_dir>/store.lock`, released on exit or crash; taken by the `pending_ops` drain, by the outbox drain (#0116) and by the IMAP sync ingest (#0122) |
| `src/graph.rs` | Microsoft Graph REST client: folders, fetch, sync, send, move, delete, read flags, search (the two passes `server_search` drives: `search_stubs`, `fetch_search_hits`) |
| `src/server_search.rs` | The two passes of a server search over several mailboxes (PERSO-175): every mailbox's newest `limit` matches as stubs (key, `Date`, `Message-ID`), or its oldest under `SearchOrder::Oldest` (PERSO-273), merged in that order and cut to `limit` (`select`), then only the survivors downloaded (`two_phase`), over a `SearchBackend` (`ImapSearch`, `GraphSearch`) into the caller's `SearchSink`; `StoreFallback` wraps the IMAP backend so a mailbox that answers `NO [BADCHARSET]` is searched in the local store instead and the sink is told which and why (PERSO-214); a `Scope` is one mailbox or, on Graph, every folder in one query with each hit labelled by its folder, and a survivor that did not download is reported to the sink as a shortfall; `message.search_server` is its one caller |
| `mp-core/calendar.rs` + `mp-core/invite.rs` + `src/invite.rs` | iCalendar receive-side parsing and send-side building. `invite` is split at `plan_invite`, which reads the sending account. |
| `mp-core/contacts/` + `src/contacts/` + `src/contacts_cmd.rs` | Contact index built from `messages` rows, frecency ranking, per-account cache at `account_dir(name)/contacts-cache.json` stamped with the `EXTRACTOR_VERSION` that built it. The rebuild, the sync hook (guarded pass, first sync and runtime tick) and the send hook fold a message in through one rule, `observe_message`, so an incrementally kept index equals a rebuild; a contact's count is the mail ever seen, so a delete lowers no count, and the rebuild reads the rows the store holds together with the address headers of every row deleted from it, which a trigger on `messages` keeps in `deleted_addresses` and a store rebuild carries across (PERSO-237); the table has no cap and nothing prunes it, and what bounds it in practice is its row size, one row per deleted message holding only its account, mailbox, From, To, Cc, Bcc and `Date:` (a few hundred bytes), so even a hundred thousand deletes stay in the tens of megabytes; a read (`contact.search`, `contact.stats`) rebuilds a missing or differently stamped cache before it answers, on a blocking thread and once per account however many reads wait (PERSO-234). Every load-merge-save and every rebuild commit holds the cache's per-account lock (`with_cache_lock`), saves replace the file atomically, and which sync and send observations a rebuild already counted is decided by when each was made, not by row id, which SQLite reuses (`contacts::window`): every observation is numbered from one process-wide counter right after its insert (a send's Sent copy as the outbox stores it, for the send that claimed it), a rebuild opens a window before its walk lists the store, merges during the window log what they saw for the commit to fold in, and once the index is written a merge drops observations numbered before the window, so a rebuild racing a sync or a send loses no correspondent. CLI: `mp contacts {search,rebuild,stats}`, rendering only. Split at the store read: the cache, the filter, the ranker, the matcher, the vCard writer and the observation rule are in `mp-core`, the rebuild and the send/sync hooks stay. |
| `src/config_cmd/` | Config subcommands: init wizard, add-account, show, set-password, oauth2-login, reset-secrets, path (`mp config open` is `cmd_config_open` in `src/main.rs`) |
| `src/calendar_cmd.rs` | What `mp calendar` and `mp event` print (PERSO-200): the `mp calendar rebuild` report (the invite fold, which writes nothing, and the server resync), the date grammar and day ranges of `mp calendar view`, and the agenda, day and week layouts, the calendar list, the event card and the free/busy rows of `mp calendar freebusy`, pure functions over the `mp_protocol::calendar` wire types and the viewer's zone |
| `mp-core/calendar_model.rs` + `mp-core/calendar_write.rs` + `mp-core/calendar_freebusy.rs` + `mp-core/windows_zones.rs` | The neutral calendar model every backend converts into (PERSO-200), what a calendar write sends and a free/busy query asks (PERSO-255), and the two generated CLDR zone tables, Windows to IANA (`WINDOWS_ZONES`) and IANA to Windows (`IANA_ZONES`) ([Server calendar](#server-calendar)) |
| `src/calendar_backend/` | The `CalendarBackend` trait, `backend_for` and the statically dispatched `AccountBackend`, the Graph backend over the `GraphFetch` seam, the EWS backend over the `EwsFetch` seam (PERSO-256), the CalDAV backend over the `DavFetch` seam (PERSO-257), and the in-memory fake tests arm (PERSO-200) |
| `src/store/calendar.rs` | The account's calendar cache: the six calendar tables, the window queries, the visibility preferences and `drop_calendar_cache` (PERSO-200) |
| `src/calendar_sync.rs` | One account's calendar sync from its stored tokens, the daily re-baseline, the per-account lock, and the invitation mail to server event lookup (PERSO-200) |
| `src/daemon/methods/freebusy.rs` | `calendar.freebusy`, the client-scoped free/busy query (PERSO-255) |
| `src/daemon/reminders.rs` | The calendar reminders: the due minutes, the firing and the decisions over the cache, the reminder clock, and the task that sleeps until the next due minute (PERSO-255) |
| `src/daemon/notes.rs` + `src/daemon/methods/note.rs` | The notes on mail (PERSO-315): `<data_dir>/notes.json` and its edits under one lock, the batch prompt the daemon alone renders, and `NoteMarks`, the note state a listing row carries; the `note.*` family keys a note by the message's account and `Message-ID` or the draft's id, resolves `note.set`'s selector to the snapshot a note keeps, decides `selector` and `orphaned` at every answer, and publishes `note.changed` on every write |
| `src/notes_sync/` + `src/graph/notes.rs` | The notes sync between two machines (PERSO-373): one message per version of a note in each account's `Mailypoppins Notes` folder, its stamp in the `Message-ID` (`wire`); the pass that merges the folder into `notes.json` and writes back what it lacks, over IMAP or Graph (`folder`); the folder hidden from Outlook by Graph's `isHidden` at creation, and on an Exchange account read over IMAP with an `[accounts.ews]` table created with `PR_ATTR_HIDDEN` and read and written over EWS alone, since Exchange's IMAP cannot see a hidden folder (`ews`) |
| `src/store/reminders.rs` | `calendar_reminders`, what fired, was dismissed or is snoozed per account and event, kept apart from the disposable cache (PERSO-255) |
| `src/calendar_view.rs` | The merged view `calendar.view` and `event.get` serve: the cached server events and the invitation mails' events, deduplicated on `UID` plus `RECURRENCE-ID`, filtered by visibility (PERSO-200) |
| `mp-core/notify.rs` | The new-mail and reminder notification text both clients show, and the TUI's notifier, shelling out to `osascript` / `notify-send` |
| `mp-core/sync_health.rs` | `SyncHealth`, the per-account outcome of the last sync, plus the `mp sync` failure summary and exit code (#0071) |
| `mp-core/timing.rs` | `TimingSpan`, which emits `[TIMING]` log lines with millisecond precision. Filter logs with `rg '\[TIMING\]'`. |
| `src/tui_tests/actions_store.rs` | The store-backed TUI action flows (#0052 A, B, C) over a real ingested store: drafting, the send/approve/mark-draft mutations and the file flows; root-crate tests since #0126 because they reach the ingest API |
| **`src/sync/`** | |
| `mod.rs` | The transport-independent sync types and the `SyncBackend` trait (#0059) |
| `engine.rs` | `run_sync`: the orchestration every backend is driven through, plus `run_sync_guarded`/`run_sync_guarded_at` (the engine lock on the ingest path, #0122), `mark_below_unmet` (#0074) and the fake-backend engine tests |
| `tick.rs` | The sequencing of one sync tick, drain, sync, drain (#0114): the body's result is carried past the sync so the tail drain still runs on a failing tick |
| **`src/store/`** | |
| `mod.rs` | `Store`: the file, the pragmas, the drop-and-rebuild contract |
| `schema.rs` | Schema v6 SQL, version stamping, required-table validation, and the identity notes |
| `read.rs` | Listings, counts, Message-ID lookup, body and HTML loading, `materialise_attachments` |
| `search.rs` | Full-text search over `messages_fts` and `messages_fts_tri` (#0043, PERSO-276): `search`/`search_ast` group the indexes' matches into one set joined to `messages`, `crate::search::to_fts_substring` (or `to_fts`, whole words, while the trigram index is still filling) renders the `MATCH` strings plus the attachment/date SQL predicates, then the `SearchOrder` the caller asks for sorts in SQL (PERSO-273): newest or oldest by `date_sort`, or the bm25 rank then newest; `fts_expression` and `index_drift` |
| `fts.rs` | The two full-text indexes (PERSO-276): `index` and `unindex`, which every writer calls for both, the trigram table's declaration, `trigram_ready` and the batched `backfill_trigram` behind `meta.fts_trigram_complete` |
| `write.rs` | The optimistic local half of a flag, move or delete |
| `drafts.rs` | The derived index over `<account_dir>/drafts/` |
| `blobs.rs` | The content-addressed blob store and its refcount discipline |
| `sweep.rs` | The retention sweep (#0060): the over-cap two-strike marker, the eviction order, `mp util gc` |
| **`src/imap_client/`** | |
| `mod.rs` | `ImapStream` wrapper, `open_imap_session()`, re-exports |
| `pool.rs` | The persistent session pool (`checkout`, `PooledSession`) and `ServerCaps`, the strict post-LOGIN capability gate (#0041) |
| `fetch.rs` | `list_mailbox_on_session` and `fetch_body_chunk_on_session` (the two-pass store fetch: the listing and flags, then one body chunk per call), `vanished_uids`, `fetch_emails*`, `search_stubs_on_session` and `fetch_uids_on_session` (a server search's two passes: a pre-rendered `SEARCH`, the seam the unified grammar lowers to, answered as UID + `Date` + `Message-ID` stubs, then the survivors whole), the arrival-coverage arithmetic |
| `store_sync.rs` | `ImapBackend` (the `SyncBackend` impl: the parallel per-mailbox listing and each mailbox's chunked body pass), `sync_mailboxes()`, `list_mailboxes()` |
| `search.rs` | `uid_search_with_literals()` (sends a rendered `SEARCH`, waiting for the server's continuation before each UTF-8 literal and answering a `NO [BADCHARSET]` with the typed `BadCharset` refusal the daemon falls back to the store on, PERSO-214), `build_imap_search_query()`, `FetchCriteria` (the structured direct-lookup path; the user grammar moved to `crate::search`, and `normalize_message_id` / `bracketed_message_id` / `parse_date_to_imap` moved to `mp_core::imap_query` and are re-exported from here) |
| `watch.rs` | `watch_mailbox()` (IMAP IDLE) |
| `ops.rs` | Single-message server ops: move, delete, read flags |
| `batch.rs` | `add_flag_in_mailboxes`: the post-send `\Answered` / `$Forwarded` bit on every copy of a message in several mailboxes, over one session |
| `sent.rs` | `ImapSentMailbox`: the APPEND seam the outbox drives, faked in tests |
| **`src/daemon/`** (the files the daemon section above does not name) | |
| `sync_outcome.rs` | `from_sync_result`: an engine `SyncResult` to the wire's `SyncCompleted` (P3b-U6), plus the `MAILYPOPPINS_DAEMON_FAKE_SYNC_OUTCOME` fake the sync-slice tests arm |
| `methods/message_server.rs` | `message.search_server` and `message.fetch` (P5-U10c): the server search every client runs (the TUI overlay, the desktop search bar, `mp mail search`), with its dedup, attachment post-filter and hit stream, and the overlay's `f` ingest |
| `state/revision.rs` | The newtypes the canonical state is addressed by: `Revision` (dense, monotonic per instance), `InstanceId`, `ConnectionId` |
| **`clients/tui/src/`** | |
| `lib.rs` | Event loop (`run_loop`), the session and event-stream drain, background result drain. One iteration drains the queued terminal events and the queued daemon events into the model and then paints once (#0108), both bounded by `MAX_COALESCED_EVENTS` and `COALESCE_BUDGET`, stopping early on an action that `Action::suspends_terminal()` flags. |
| `session.rs` | A re-export of `mp_client::session`: the one daemon connection, a thread with a current-thread runtime on it, `call` / `dispatch` / `events`, `handle()` (the weak-sender door a worker thread owns), and `Connector`, the two function pointers the binary hands in |
| `queries.rs` | Every read, as typed functions over the object-safe `Queries` trait (`mp_client::queries`, re-exported), plus the uid index and the row-delta decoder |
| `commands.rs` | `route()`, the exhaustive `Action` classification table, and `dispatch()`, which turns a daemon-routed action into its calls |
| `events.rs` | `Incoming` (re-exported from `mp_client::events`), the subscription drain, `App::apply_event` and the watermark, and the rebootstrap a resync or a reconnect costs |
| `actions.rs` | `handle_action()`, the side-effect dispatch for the `Action` variants `commands::dispatch` hands back: the client-only ones and the overlays |
| `bg.rs` | `handle_bg_result()`, processing background task completions, and `land_sync`, shared by a tick this client asked for and one it heard about |
| `helpers.rs` | Terminal suspend and resume, editor, `resolve_send_account`, and `fetched_to_email_entry`, the list row of a server search hit (the search itself is the daemon's `message.search_server`, `LST-08`) |
| `clipboard.rs` | System clipboard with OSC 52 fallback |
| `event.rs` | Crossterm event polling: `poll_event` waits up to the 250 ms tick, `poll_pending_event` takes an already-queued event without waiting (the drain step, #0108). Both return `None` for an event we do not model. |
| `theme.rs` | Named themes over semantic colour slots, every one drawn as cards, and `Depth`, read once at startup: the theme's own colours when `COLORTERM` is `truecolor` or `24bit`, the nearest of the 256 xterm colours otherwise (with `border` raised to `text_faint`), and a monochrome theme under a non-empty `NO_COLOR` |
| `glyphs.rs` | Every glyph the TUI draws besides frame lines, each with its plain form, and the process-wide set `glyphs = "plain"` selects; a glyph with no plain form is left out together with the space after it |
| `diagnostics_tests.rs` | The activity overlay's half of the daemon diagnostics contract (P6-U7); the socket half is `tests/daemon_diagnostics.rs` |
| `events_resync_tests.rs` | What an `Incoming::Resync` costs an account that had already opened (Phase 5 review): the bootstrap must still correct its mailboxes, counts and cached listings |
| **`clients/tui/src/app/`** | |
| `mod.rs` | `App` struct, `new()`, `update()`, account sync, core state helpers |
| `bootstrap.rs` | `App::shell`, `App::from_bootstrap` and the two `apply_bootstrap` entries (startup, which skips an account that already opened, and resync, which does not) |
| `types.rs` | `EmailEntry`, `AccountState`, `BgResult`, `Action`, `Focus`, `MailboxKind`, mailbox builders, and the three wire-row mappers (`entry_from_row`, `entry_from_draft`, `entry_from_skip`) |
| `keys.rs` | `handle_key()` dispatch and all `handle_*_key()` methods |
| `keymap.rs` | The single `KEYMAP` table behind the help overlay, the status line's hints and `mp util dump-keys` |
| `jump_date.rs` | The closed date grammar behind jump-to-date (`g t`, #0017): pure, clock-free, `parse_jump_date(input, today)` |
| `tier.rs` | `width_tier`: wide from 150 columns, medium from 100, narrow below, read by the layout and by the keys that move between cards, so a key that focuses a card the tier does not draw zooms it in. The narrow tier draws no Activity card, so in the Mail view below 100 columns `!` opens the activity log overlay instead of toggling the card, and the status line says the latest status message |
| `date_group.rs` | The list's date groups (`today`, `yesterday`, `this week`, `last week`, `older`), derived from a row's `date_sort` against the local date |
| `thread_position.rs` | The open message's place in its conversation, oldest first, for the reader's title and the status line |
| `today.rs` | The sidebar's today agenda: the active account's timed events of today, one `calendar.view` for the day |
| **`clients/tui/src/ui/`** | |
| `mod.rs` | `view()`, the top-level layout: the canvas painted in the theme's `bg` (nothing under `terminal`, whose `bg` is `Reset`), the top line and a gap row, the cards of the width tier (`app/tier.rs`) for the frame's width, a gap row and the status line on the last row, then the shared overlay dispatch, and last the depth pass that brings the frame down to the terminal's colour depth (`theme::Depth`). The wide tier sets the 24-cell sidebar, the list and the 80-cell reader side by side, one canvas cell apart, with the Activity card at the foot of the sidebar column; the medium tier puts the sidebar above the list in the left 35% and the reader in the right 65%; the narrow tier draws one card, the list or the focused pane. The #TKT-0044 pane zoom draws one card over the whole content area and keeps the status line |
| `topline.rs` | The top line: the Mail, Contacts and Calendar pills, the current one in the link colour, and on the right the active account (its address from 120 columns) with its Inbox's unread count in a pill |
| `sidebar.rs` | The mailboxes card with the account alerts, the agent notes and today's agenda under the mailboxes, and the Activity card (`render_activity_log`) |
| `list.rs` | The message list card: one line per message under the date-group headings, the marker, sender, subject and date columns, the one-line input of the filter and the prompts with its single caret, and the `i/n` position in its foot; the jump-to-date and attach-file prompts name their Enter and Esc in its bottom border (PERSO-403) |
| `headers.rs`, `preview.rs` | The reader card: the header section, then the body under its rule, with each run of quoted lines folded to one row until `T` unfolds them, and the open message's place in its conversation in its title |
| `status.rs` | The status line, one line without a box. Its pills come first: the mode, the profile, the Mail view's mailbox, conversation position and list position, the Calendar view's week and invitations to answer, the sync state and the waiting reminders. In the Mail view below 100 columns, where no Activity card is drawn, the latest status message follows the mode pill in its level's colour while its ticks run, cut to the room the view keys leave, and the other pills and the hints give way to it in their usual order. The context's hints from `KEYMAP` follow, right-aligned, and the line ends on `Space Views`, the leader whose own list names the three views. On a short line the pills that repeat a card give way first, then whole hints by `hint_priority`, and a line too short for `Space Views` shows none of it. The palette and the help overlay show their own badge and keys, and while a text input holds the keyboard (`App::text_input`: the mail filter, the jump-to-date, attach-file and note prompts, the contacts search) the line shows the profile pill alone |
| `compose.rs`, `activity.rs` | The compose wizard and the activity overlay |
| `calendar.rs`, `calendar/cards.rs`, `mini_month.rs` | The Calendar view: the agenda and the day and week grids, and on the wide tier the left column of the mini-month, the calendars card and the event card of the event under the cursor |
| `contacts.rs` | The Contacts view |
| `overlays.rs`, `search.rs` | Confirm dialog, attachment picker, persistent error, help overlay, server search, and the signatures manager (`cs`, #0107): the signature files with the default starred, `Enter` to set or clear it, `e`/`n`/`r`/`d` for edit, create, rename and delete, every mutation going through `crate::signatures`. The server-search overlay (`f`) is the Outlook-shape form (#0086b): a scope toggle, `From`/`To`/`Subject`/`Keywords` text fields, custom `After`/`Before` dates, an attachment toggle, and an `Advanced` raw-grammar line. The form builds a `search::Query` AST directly (via `SearchForm::build_query` -> `search::from_cli`, no string concatenation) and `Action::ServerSearch` carries the parsed `Query`; a non-blank `Advanced` line takes over and greys the structured fields. |
| `widgets.rs`, `util.rs` | Shared widgets: the card and its title, in a pill of the focus colour when focused (`card`, `card_titled`), the pills, the panel and modal shells; display-width and `truncate` helpers |

## TUI layering

Since Phase 5 of the daemon migration (#0124) the TUI is a client of the daemon rather than a caller of the engine, and since P5-U10f (#0126) it is a crate of its own, `clients/tui`, which links `mp-core`, `mp-client` and `mp-protocol` and cannot name the engine at all.
`src/lib.rs` re-exports it as `mailypoppins::tui`, so every path in this document and in the tests resolves where it did.

### The shape

- The TUI follows The Elm Architecture.
`App::update()` is a state machine (`Message -> State`).
Side effects are dispatched as `Action` variants and executed either by `commands.rs::dispatch()`, which turns the action into daemon calls, or by `actions.rs::handle_action()`, which owns the ones no daemon can perform.
- `ui/` renders from `App` state only.
It opens no store, runs no SQL and performs no I/O.
- `app/` is not pure in that sense, but what it does now is call the daemon rather than open a database.
The protocol boundary stays absolute: no SMTP, IMAP, MIME or Graph code in `app/` or `ui/`.
- Account state proxy pattern.
`App` holds a `Vec<AccountState>` plus top-level proxy fields (mailboxes, list index) that mirror the active account, with `save_to_account()` and `load_from_account()` syncing on switch.
This avoids routing every key handler through indirect access.
- Mutations are optimistic and stay so: the daemon commits the row change and the owed server op in one transaction and answers, which is what `settle: false` on the five message mutations means and why a thousand-row selection costs no network on the keystroke (#0039, P5-U6).
The runtime drains the op once the account's mutations go quiet for 1.5 s, one drain for the whole selection (#0133), and a `mutations.rolled_back` event brings back any row the server refused.

### The session thread

`crates/mp-client/src/session.rs` owns the one connection (re-exported as `mp_tui::session`).
It is a thread of its own with a current-thread tokio runtime on it, because `mp`'s `main` is already inside a runtime that `run_loop` cannot block on, and a `Connection` holds a `UnixStream` registered with the runtime that created it.
The UI thread talks to it over channels: `dispatch` posts and forgets, `call` blocks for the answer, and `Session::handle()` hands a worker thread a `QueryHandle` holding a weak sender, so quitting closes the channel under every worker instead of joining on one.

The connect routine is injected rather than called: `Session::connect` takes a `Connector` of two function pointers and `mailypoppins::daemon::client::tui_connector` builds it, because the socket path, the on-demand start and the `MAILYPOPPINS_DAEMON_REQUIRE` flag are the binary's and this crate links neither the daemon nor the lifecycle.
There is still one connect routine in the tree, and the two halves differ in one way only: `open` may end the process with the exit-4 diagnostic, `reopen` answers `None` so a TUI in raw mode is not ended by a sentence printed into it.

The session comes up **before** the terminal does.
`client_session` may start a daemon and may end the run with the exit-4 diagnostic, and neither reads well through a terminal already in raw mode on the alternate screen.
A first paint therefore costs a connect and a handshake, and on a cold start the daemon's own start as well; `docs/baselines/phase5-gate-evidence.md` measures both.

The thread `select!`s over the call channel and the notification stream, so an event does not wait for the next keystroke.
A closed socket refuses every in-flight call at once rather than waiting out the 30 s ceiling, posts `Disconnected`, and retries the connector's `reopen` on a widening gap from 250 ms to 2 s.

### Queries

`clients/tui/src/queries.rs` is every read, as a thin layer over `mp_client::queries`.
`Queries` is an object-safe trait with one method, `call`, implemented for `Session` and for `QueryHandle`, so a query layer is testable against an in-process `Dispatcher` without a socket.
The typed reads are `mp-client`'s and answer protocol types; the TUI's own `list_emails`, `mailbox_counts`, `message_body`, `draft_body`, `thread`, `calendar_view`, `message_invite` and `message_ics` map those onto `EmailEntry`, `MailboxInfo`, `CalendarEvent` and `MessageRef`, and turn a refusal into an empty pane and a line in the log, which is presentation and therefore the client's.

A wire row is a `MessageListRow` and goes through `entry_from_row`, the same mapper the store-backed oracle in `src/tui_tests/oracle.rs` feeds, so the two are equal by construction rather than by inspection; `mp mail list` and `mp mail search` decode through the same `mp_client::queries::row_from_wire`.
`MessageRowDelta` is `mp-client`'s and carries the protocol row; the TUI's `apply_row_delta` folds it into a `Vec<EmailEntry>`.
A held `EmailEntry` list is keyed by `messages.id`, carries no uid, and the daemon removes a row by `(mailbox, uid)`, so the TUI keeps a process-wide `(account, mailbox) -> (uid -> id)` table; a uid it does not know owes a refetch rather than a guess.
`mp-client`'s own `apply_row_delta` over `Vec<MessageListRow>` needs no such table, because the protocol row carries the uid.

### Commands

`clients/tui/src/commands.rs` is every write.
`route()` classifies all fifty `Action` variants exhaustively, with no wildcard arm, into `Daemon` (the methods it issues, in issue order), `ClientOnly` (editor, browser, clipboard, file picker, terminal suspend) and `Local` (pure UI state).
`dispatch()` returns `true` when it handled the action and `false` when `handle_action` still owns it; a refusal from the daemon is not a `false`, it lands on the status line exactly as a refused store mutation did.

An operation-kind method (`sync.quick`, `sync.full`, `send.approved`, `calendar.rsvp`) answers `{operation_id}` at once and finishes later.
The arm records the id against what it is awaiting and returns; there is no worker thread and no poll.

### Events

`clients/tui/src/events.rs` replaced the two watcher threads.
`Incoming` (`mp_client::events`) carries the decoded events *and* the connection's own state (`Resync`, `Disconnected`, `Reconnected`) on one channel, which is what keeps a reconnect from overtaking the last event of the dead instance.
`drain()` runs in the same pre-draw pass as the terminal drain and is held to the same two bounds, `MAX_COALESCED_EVENTS` and `COALESCE_BUDGET`, so a first sync of a large mailbox publishing a row per message cannot starve the paint.

`App::apply_event` consults the watermark before it looks at a kind: an event above it is applied and moves it, however far above (a coalesced stream skips numbers), one at or below it is a duplicate the snapshot already carries, and one from an instance this client never bootstrapped against is refused, stickily.
The watermark is `mp_client::StateTracker`; `EventState` wraps it with what is the TUI's own, the `Awaited` table of operations this client started (its variants name account indices and search generations, which are the TUI's model) and the ended-hold ring.
`App::apply_bootstrap` is the only thing that sets the watermark, which is why a resync and a reconnect are both spelled "bootstrap again"; `App::apply_resync_bootstrap` is the recovery entry and, unlike the startup one, it replaces the mailboxes, the counts and the listing caches of an account that had already opened.

### The watchers are the daemon's

`imap_watch`, the Graph poller, `watcher_loop` and `WatchEvent` are gone from the TUI; `src/daemon/runtime/watcher.rs` is where they went.
One IDLE round of 300 s per IMAP account and one 60 s round per Graph account, the same numbers and the same backoff curve the TUI's threads used, and a round that sees the mailbox move runs one quick tick and publishes the counts that moved with it. A Graph round walks the inbox's `/messages/delta` from the previous round's resume point rather than listing the inbox (PERSO-223); it starts over from a new `$deltatoken=latest` after a walk Graph refused, reporting one change since what moved meanwhile is unknown, and lists the inbox only on a tenant that gives no token.
The TUI keeps no watcher flag: a lost daemon session is a warning line in the activity log and a reconnect another, as the desktop's reconnecting banner says it.

### No sessionless fallback, and the oracle that replaced it

An `App` with no session reads nothing: an empty list, zeroed counts, no preview, no agenda and no invitation card, each with a line in the log.
That is P5-U8's "no direct fallback" made structural in P5-U10e, and P5-U10f makes it unfalsifiable: `clients/tui` cannot open a store, because it cannot name one.

The store-backed readers the query layer replaced are `src/tui_tests/oracle.rs` now, in the crate that owns the store, and they have one caller: the equality suites.
`src/tui_tests/queries.rs`, `invites.rs` and `types.rs` compare every daemon-backed answer field for field against the answer the oracle produces over the same seeded store, in the same process, which is what makes each served method a *move* rather than a second implementation whose drift nobody would notice.
`tests/tui_daemon_recovery.rs` asserts the other half as a lock, by taking the account's engine lock during the outage from a second open file description: a failed call degrades and never recovers itself out of the store.

`TUI_APP_STORE_RESIDUE`, the table in `src/tui_tests/queries.rs` that named the `open_store` calls the app module was allowed to keep, is empty for the same reason and stays as a gate: an empty allow-list fails on the first store open anyone adds back.

### The TUI's own tests, and the ones the root crate kept

The TUI crate carries 302 tests and the root crate's `src/tui_tests/` carries 166, and the split is not by subject but by what each test has to link.
Everything that drives the model, the keys, the views and the query layer against hand-built rows stayed with the code it tests.
What moved in P5-U10e is every test that reaches something a client crate may not: the store, the ingest path, and the daemon's own `Dispatcher`, which is what `TestDaemon` builds a fixture on and which is how a client test can be pinned against the daemon's real method bodies rather than a JSON mock.

The daemon-backed golden frames are the clearest case of the split: the twenty hand-built frames and their fixtures are `clients/tui/src/ui/golden_frames.rs`, and the twenty-three frames built from a real `state.bootstrap` are `src/tui_tests/golden_frames_daemon.rs`, which renders the same fixtures through `mp-tui`'s `test-support` feature and asserts each frame byte-identical to its hand-built twin.
Two families, two snapshot directories, one set of fixtures.

### The crate move, done

The plan's shape was `clients/tui` depending on the client crates and on nothing else, and it took eleven units because the obstacle was never the engine residue the allow-list recorded.
It was the shared modules the allow-list deliberately does not scan: the TUI reached twenty root-crate modules, fourteen of which (`config`, `parse`, `types`, `selector`, `search`, `contacts`, `draft`, `signatures`, `notify`, `timing`, `invite`, `calendar`, `sync_health`, `reconcile`) are not engine modules at all, and their own closure was about 15 000 lines across sixteen modules.
ticket #0126 carries the unit table and what each one measured; the order it went in:

| unit | what it did |
|---|---|
| P5-U10a, P5-U10b | `crates/mp-core`: eleven modules whole and the engine-free halves of six more, plus `addresses` out of `send` |
| P5-U10c | the four surfaces (`message.materialise_markdown`, the `selector` on the listing row, `message.search_server`, `message.fetch`), then the contacts refresh, the agenda and the invite blob |
| P5-U10d | `message.thread`, `draft.create_from_message`, the drafts poll against the daemon's watcher, and the outbox badge as a deletion |
| P5-U10e | the sessionless oracles and the 165 tests that read one, into `src/tui_tests/` |
| P5-U10f | `git mv src/tui crates/mp-tui/src`, the connector, and the guards re-pointed |

Two things the move itself decided.
`DraftFromSource` went to `mp_core::draft`, beside the `SourceMessage` whose kind it names, because the compose wizard picks the kind before any draft is built while the builder that consumes it needs an index and stays in the root crate.
And `ENGINE_MODULES` lost `secrets` and `oauth2`: they have lived in `mp-core` since P5-U10a, and a list naming two modules the `crate::` scan cannot reach reads as coverage it does not have, so the gate for those two is a text scan of the TUI crate for their `mp_core::` spellings instead.

## Multi-account

Config uses an `[[accounts]]` array.
Each account has independent IMAP/SMTP settings and mailbox mappings, and its own store, blob directory and secrets keys (`smtp-password-{name}`, `imap-password-{name}`).
Signature files are shared across accounts; what is per-account is which one is the default (`app_state`).
The TUI shows one account at a time, switching through the `ga` account picker, and watches all of them for new mail simultaneously.
CLI commands target an account via `--account` and default to the first.

## Selector contract

No CLI input position takes a filesystem path (#0050).
A message is named by `[mp://<account>/][<mailbox>/]<key>`, and the canonical form every command prints is the fully qualified `mp://<account>/<mailbox>/<key>`.
Elision is positional: without the scheme, the account comes from `-A/--account` or the default account and the mailbox from `--mailbox` or the command's declared default scope.
The namespace (received mail or drafts) is fixed by the command, never sniffed from the string, so a Message-ID that happens to look like a draft id cannot be reinterpreted.
Resolution is one indexed lookup; an ambiguous key lists every candidate and asks for `--mailbox` rather than picking one.
Two copies of one Message-ID in one mailbox are listed as `mp://<account>/<mailbox>/<key>/<uid>`, the trailing UID naming the copy, since `--mailbox` cannot tell them apart (PERSO-239); the canonical form never carries it, because a UID changes when the message moves.
Every listing prints the same UID-qualified form for a row whose mailbox holds a twin, and the canonical form for every other row (`selector::Twins`, `Selector::for_listed`, PERSO-244): the daemon renders it into each listed row, asking the store for twins a page or a folded conversation left out, and the CLI prints the daemon's spelling instead of rendering its own.
The server op a move, delete or flag toggle queues carries the store row's UID (`ops::ServerCopy`, PERSO-238), so it acts on the row's own copy when a folder holds two under one Message-ID, rather than on whichever one a `Message-ID` search lists first.
It also carries the UIDs the store binds to the row's twins in that folder (`ServerCopy::siblings`), read when the op is queued: when the row's UID holds nothing any more (another client moved the message out and back), the op takes the folder's one copy for its own only if no twin row stands for it (`imap_client::ops::resolve_copy`).
A move or delete that takes no copy converges as not found only when a completed run explains the miss: no copy left in the source, or only twins' copies, with the message already in a move's destination; any other miss is an ordinary error, which the drain retries and then rolls back.
On a Graph account the op carries the row's Graph item id instead (`ops::GraphCopy`, PERSO-245) and looks the message up in its source folder only, where it used to take the first item of a mailbox-wide `Message-ID` lookup, which could be the copy filed in another folder (`graph_ops::resolve_item`).
It acts on that item; with no id recorded it acts only on a folder that holds one copy.
A recorded id that is not in the folder is never replaced by a remaining copy, unlike a stale UID: the store keeps one row per folder and Message-ID on a Graph account, so a twin has no row whose id would mark it, and a replay of a move that landed would move it too.
Graph's immutable ids (`Prefer: IdType="ImmutableId"`) would survive moves, but the sync and its downloads use default ids throughout; switching them is a change to every listing and download, left until it can be tried on a live account.

## Performance-critical invariants

These exist for measured reasons; do not regress them without re-measuring.

- **Pass 1 covers the full window.**
The flags it collects are the only server-to-local channel for the whole status axis (`\Seen`, `\Answered`, `$Forwarded`), so any "probe fewer UIDs first and bail early" optimisation silently breaks read/unread sync and the answered/forwarded state with it.
This happened once already (#0004).
IMAP states the whole flag set and is truth for all three bits (`ingest::apply_flags`); Graph knows only `isRead` and merges that one bit in (`ingest::apply_seen_flags`), so a Graph pass cannot erase an `\Answered` no Graph call can restate.
- **The prune is clamped to the window's UID range.**
`UID SEARCH ALL` returns the whole mailbox but the window is only its newest `limit` UIDs, so only a known UID *between* the window's lowest and highest is provably gone from the server.
Negative UIDs (the local-move sentinel) and hash-sized UIDs (an APPEND with no `APPENDUID`) fall outside by construction.
- **The Graph prune runs only on a pass that saw everything, and never on a fresh row.**
Graph enumerates the whole folder, so there is no UID range to clamp to; what stands in for the clamp is that every target must have enumerated in full and downloaded its whole backlog before any prune applies (a capped quick sync defers them), and that a row dated within `ingest::PRUNE_MIN_AGE_SECS` of now is skipped.
The age window is what keeps the prune from deleting the copy of a just-sent message, which the store files under our own Message-ID and the server lists under one of its own (#0065).
- **Prunes run after every target is ingested.**
Targets sync in order, so pruning inside the loop would delete the inbox row of a message archived elsewhere before the archive pass ingests it, leaving a window with no row anywhere and blobs dropping to refcount zero.
Both backends hold their prunes back for this reason.
- **The integrity check is amortised.**
It is a full walk of the file, so it runs once per file per process, not once per open.
- **Read-flag updates land in one transaction per mailbox**, not one commit per message.
- **Queued mutations.**
A mutation enqueues into the durable `pending_ops` queue and applies locally at once, spawning no background job.
Nothing defers a fetch or sync behind it any more: #0039 retired the mutation-count gate and the "Quick sync queued (N ops pending)" stacking it needed, and #0076 removed the vestigial always-zero field it left behind.
The owed server op is drained by the account runtime's debounced drain 1.5 s after the account's last mutation (#0133), or at the next sync/fetch resume point if one comes first.

## Data and config layout

User-owned config:

- The config file is `~/.config/mailypoppins/config.toml`, a multi-account `[[accounts]]` array.
  It is user-edited and holds connection and account-level settings.
- The secrets file is `~/.config/mailypoppins/secrets.enc`, machine-bound encrypted (see [secrets.md](secrets.md)).
- The signatures directory is `~/.config/mailypoppins/signatures/`, one `<name>.md` per signature (#0107).
  App-managed rather than user-owned, but it sits under the config dir because a signature is something the user also edits by hand; the selection of a default is app state and lives in the data dir instead.

All three live under `config_dir()`, overridable with the `MAILYPOPPINS_CONFIG_DIR` env var, which mirrors `MAILYPOPPINS_DATA_DIR` and is what the CLI integration tests point at a tempdir.

The directory was `~/.config/email` before #0022, and `config::migrate_legacy_config_dir()` moves it once, at startup in `main()`, before anything reads config or secrets.
This does not contradict the no-migrations invariant: that invariant is scoped to data formats, secret storage and wire protocols, and a directory rename reads not one byte inside the directory.
A hard cut would instead have cost every stored SMTP/IMAP password.
The move is one `fs::rename` and nothing else, which is what makes it idempotent and safe under two concurrent `mp` invocations: the loser of the race gets `ENOENT` and treats old-absent plus new-present as success.
There is no copy fallback and, more importantly, no read fallback: a rename that fails names both paths and the exact `mv` to run and exits 1, because a client that quietly kept reading `~/.config/email` would never finish the move.
Setting `MAILYPOPPINS_CONFIG_DIR` skips the move entirely, since an explicit override must not carry a migration side effect.

App-managed data, all under `mailypoppins_data_dir()`:

| Platform          | Default `mailypoppins_data_dir()`                          |
|-------------------|------------------------------------------------------------|
| macOS             | `~/Library/Application Support/mailypoppins`               |
| Linux (incl. WSL) | `$XDG_DATA_HOME/mailypoppins` (def. `~/.local/share/mailypoppins`) |

Layout under the data dir:

```
<data_dir>/
  accounts/<name>/store.sqlite3          # the per-account store (plus -wal, -shm)
  accounts/<name>/blobs/ab/cd/<sha256>   # bodies, raw messages, attachments
  accounts/<name>/drafts/*.md            # the only local truth
  accounts/<name>/attachments/<message-id>/   # materialised for forward drafts (#0006)
  accounts/<name>/contacts-cache.json
  voice-snapshots/<name>/<draft-id>.json # a draft as created and as sent, for the listed accounts
  blocked-senders.json                   # the blocked senders of every account (PERSO-261)
  blocked-senders-owed.json              # the Inbox moves a block still owes an account
  notes.json                             # the notes on mail of every account (PERSO-315)
  login-holds.json                       # the logins a server refused and their holds, no secret (PERSO-309)
  login-holds.lock                       # flock target of its saves, never unlinked
  tokens/<name>.enc                      # Graph encrypted refresh tokens
  state.json                             # app state (#0107): per-account default signature
  logs/mailypoppins-YYYY-MM-DD.log       # capped at 200 MB in total (crates/mp-core/src/logfile.rs)
```

`voice-snapshots/` holds the drafts of the accounts `[voice_snapshots] accounts` lists (default `["tum"]`, `[]` turns it off), for the voice lane of the nightly reflection loop (`src/voice_snapshot.rs`).
The daemon writes `<draft-id>.json` when one of its draft-creating methods (`draft.create`, `draft.reply`, `draft.forward`, `draft.create_from_message`, `contact.vcard_draft`) has written the file, before the answer goes out: `draft_id`, `account`, `created` (RFC 3339, UTC), `subject`, `to_domain` (the first `to:` recipient's domain, never an address) and `body`, the Markdown body as created; both `body` and `sent_body` are cut above a reply's or forward's quote marker (`mp_core::draft::reply_area`), keeping the writer's text and signature and leaving out the attribution line, the forwarded header block and the quoted original, which name the original's people and are their writing; text written into the file later is only in the send's `sent_body`, so a writer that has its text first hands it over at creation (`mp draft new --to --cc --subject --body-file`, `mp draft reply --body-file`, `mp draft forward --body-file`, the `body` of the three methods).
The send that delivers the draft, live (`send::send_draft`) or completed by a resume (`send::retire_draft_of_row`), adds `sent_message_id`, `sent_at` and `sent_body` before the draft file is settled, and only to a snapshot that exists, so the send side reads no setting.
Every write prunes the account's snapshots created more than 90 days ago, and a snapshot that cannot be written is a logged warning that blocks neither the draft nor the send.

Nothing under `accounts/<name>/` is created eagerly: `mp config init` makes the account directory, the first sync makes the store and its blob directory, and the first draft makes `drafts/`.
Override the root via the `MAILYPOPPINS_DATA_DIR` env var, which tests use and which doubles as the escape hatch for a portable location.

Named profiles (PERSO-176, `crates/mp-core/src/profile.rs`) move both roots: on profile `<name>`, `config_dir()` is `~/.config/mailypoppins/profiles/<name>` and `mailypoppins_data_dir()` is `<data_dir>/profiles/<name>`, so the store, drafts, tokens, `secrets.enc`, logs, runtime directory and socket of a profile are its own and a second daemon serves it.
The OS keyring is not under a root, so its service name carries the profile instead (below).
No profile, an empty `MAILYPOPPINS_PROFILE` or the name `default` are the paths above, unchanged.
The resolvers read only `MAILYPOPPINS_PROFILE`; `mp` turns `--profile` into it in a synchronous `main`, before the tokio runtime and the logger exist, so every process it spawns inherits the profile.
`--profile` wins over the variable, a name is 1 to 12 ASCII letters, digits, `-` or `_` (the macOS socket path limit), and a profile beside `MAILYPOPPINS_CONFIG_DIR` or `MAILYPOPPINS_DATA_DIR` is refused with exit 2 naming both.
The legacy `~/.config/email` move is skipped on a profile, since that directory is the default profile's.
The TUI's status line carries a `profile <name>` pill in every context (`App::profile`), so the demo profile cannot pass for the real mailbox.
The desktop app reads the same `--profile` launch argument at the top of `run()` through `mp_core::profile::flag_in_args` and `apply`, so its sidecar daemon, editor and terminal inherit the profile; its window title and the foot of its sidebar (`version_info.profile`) name it, the foot being what shows on the Mac, where the title bar is hidden.
Nothing walks the config or data root recursively, so `profiles/` is never read as the default profile's files.

`retention` is parsed and validated in config but not enforced yet: the blob store grows without bound until #0060 lands.

The OS keyring service name (when the keyring backend is opted into) is `mailypoppins` on the default profile (constant `KEYRING_SERVICE` in `crates/mp-core/src/secrets.rs`) and `mailypoppins-<name>` on profile `<name>` (`keyring_service`), so a profile can neither read nor overwrite the default profile's passwords.
It was `email-cli` before #0022, and on the default profile `get` falls back to that name so a user who opted in before the rename is not locked out of stored credentials; `set` and `delete` touch the new service only, so the next `mp config set-password` migrates the credential and leaves a harmless stale entry behind.
A profile never falls back, to `email-cli` or to `mailypoppins`: profiles postdate the rename, and an entry under either name is the default profile's.

## Testing

- `cargo test --workspace` runs every test, the parity harness, the six daemon slice suites and the soak file included; the count is not kept here, since nothing would check it, and `tests/test_selection_guard.rs` is what fails when a workspace change silently stops compiling a file of tests.
All of them run offline, the plain selection in a few seconds.
- Unit tests are inline `#[cfg(test)] mod tests` in each module; integration tests live in `tests/` and use `tempfile::tempdir()` plus `MAILYPOPPINS_CONFIG_DIR` and `MAILYPOPPINS_DATA_DIR` for isolation.
- `insta` snapshots cover `markdown_to_html`, the whole `mp --help` surface (`tests/cli_help_snapshot.rs`) and the TUI golden frames (`clients/tui/src/ui/golden_frames.rs`).
`cargo insta review` approves changes; a diff there is a decision, not an approval reflex.
- The store side is fixture-driven: `tests/store_ingest_integration.rs` ingests real RFC822 bytes and asserts rows, blobs, refcounts and FTS state; `tests/store_search_integration.rs` asserts the search itself (ranking, phrases, prefixes, unicode, mailbox and account scope) and that the index does not drift across re-ingest, a UIDVALIDITY rebind, a move, a delete and a prune; `tests/outbox_integration.rs` drives the state machine against a fake Sent mailbox.
- The sync engine (`src/sync/engine.rs`) is tested offline against a fake `SyncBackend` (#0059): ingest and cursor advance, the #0074 arrival mark and its give-up bound, the UIDVALIDITY reset, the deferred prune pass and its account-wide coverage gate, `dry_run`, the flag application, and the departures gate, whose fake backend commits moves and deletes while the server is being listed (PERSO-240).
  `ops.rs` and `batch.rs` still have none: their seam is `ops::run_op`, not this one.
  The Graph pass is tested through the same engine with its folder scripted (`graph.rs`'s `ScriptedGraph`, over the real listing `graph::backend::folder_listing`), departures gate included (PERSO-245), and the Graph move, delete and read toggle against an in-memory mailbox behind `graph_ops::GraphItems`.
- There is no IMAP/SMTP mock server.
