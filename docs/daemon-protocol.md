# Daemon protocol

The daemon owns the store, the account runtimes, and the sync engines, and every client reaches them over one JSON-RPC 2.0 connection.
This document is the contract for that connection: framing, the handshake, the method families, the error table, and the event semantics.
The Rust types live in `crates/mp-protocol`, and `crates/mp-protocol/fixtures/*.json` pins one committed example of every public shape.
A change to a field name, a numeric code, or the version range needs an entry in the protocol changelog at the end of this file.

## Transport and framing

A client opens a persistent full-duplex Unix-domain socket connection at `<data_dir>/runtime/daemon.sock` and keeps it for its lifetime.
The socket is created with mode 0600 inside a 0700 runtime directory, so the filesystem is the only access control the protocol relies on.

One message per line, UTF-8, terminated by a single `\n`.
A frame contains no raw newline: `serde_json` escapes newlines inside string values, so message bodies and subjects travel through line framing untouched.
`mp_protocol::frame::encode` produces exactly one frame, and `mp_protocol::frame::Decoder` reassembles frames from arbitrary read boundaries.

A request frame is capped at `MAX_REQUEST_BYTES`, which is 1 MiB.
The cap counts the terminator, so a frame of exactly 1 MiB is accepted and one byte more is refused.
It is enforced on the decoder's buffer rather than on a completed line, so a client that streams past the limit without ever sending a terminator is cut off instead of buffered.
The response direction carries its own cap, `MAX_RESPONSE_BYTES`, which is 16 MiB, which is why `Decoder::new` takes a limit instead of reading either constant.
Both sides read that one constant: the daemon refuses to write a reply above it and answers `frame_too_large` with `{limit, seen}` on the request's own id, and a client sizes its decoder by it, so an oversized answer is a named error on both ends rather than a truncated frame on one and a dropped connection on the other.

Not every frame from the daemon is an answer or an event.
`message.list_stream` sends one mailbox as `message.rows` notifications on the calling connection, each its own frame, and a chunk closes once its rows reach `ROWS_CHUNK_BYTES`, which is 1 MiB.
A chunk frame is therefore at most 1 MiB plus one row plus its envelope, sixteen times under the response cap, so a listing of any length crosses the socket without one frame having to hold all of it ([The streamed listing](#the-streamed-listing)).

A breach of the cap, invalid UTF-8, or invalid JSON closes that connection and nothing else.
Other connections and the daemon itself keep running.

Large payloads do not travel as base64 inside a frame.
The daemon materialises attachments and other oversized results as files and returns a path with an explicit lifetime.

## Message shapes

A request carries `jsonrpc`, an optional `id`, a `method`, and an object `params`.
An absent `id` marks a request that expects no answer, and it is omitted from the JSON rather than sent as `null`.
`params` is always an object, never positional, and no method accepts SQL, a table name, or an internal store path.

A success response carries `jsonrpc`, the request's `id`, and a `result`.
An error response carries `jsonrpc`, the request's `id`, and an `error` of `{code, message, data}`, where `id` is absent only when the request could not be parsed far enough to read one.
`data` is omitted when the error code fixes no payload.

A notification carries `jsonrpc`, a `method`, and object `params`, and never an `id`.

A request id is a number or a string, and the daemon echoes back the value it received unchanged.

## Versions and the handshake

The protocol version is an integer, independent of the application version.
This build advertises the range `{min: 1, max: 1}`.

The first request on a connection is `initialize`, and it is the only method a client may call before initialization succeeds.
Its params are:

- `client.type`, one of `cli`, `tui`, or `gui`, and `client.version`, the client's application version. A fourth kind is `-32602`: a daemon that branches on the caller may not be handed a kind it has no branch for.
- `protocol.min` and `protocol.max`, the range the client can speak.
- `capabilities.required` and `capabilities.optional`, identifier lists.
- `identity.data_dir` and `identity.config_dir`, sent always and as a pair.

The identity pair is unconditional because `MAILYPOPPINS_DATA_DIR` and `MAILYPOPPINS_CONFIG_DIR` are independent.
A client with only the config override set would otherwise reach a daemon holding different config, secrets, and signatures.

The result names:

- `daemon.version`, the daemon's application version.
- `protocol.selected`, the version both sides will speak, always inside the daemon's range.
- `instance_id`, which identifies this daemon process and appears in every event.
- `capabilities`, the identifiers the daemon offers, in the daemon's own order.
- `platform`, the host and transport facts a client cannot infer: `os` as Rust names it (`linux`, `macos`) and `transport`, which is `unix_socket` on every connection this build serves.
- `lifecycle`, the shutdown and restart behaviour of this instance: `idle_shutdown_seconds`, `restart_required`, `shutdown_on_last_client`. A daemon that runs until it is stopped reports a null idle timeout and both flags false.
- `config_status`, the current state of the configuration on disk: `state` of `ok`, `absent` or `invalid`, the `path` the daemon read, the `accounts` count, and `problems`, whose first entry is the message a client shows the user when the state is `invalid`.

A daemon serves in all three configuration states.
An absent or unparseable `config.toml` is zero accounts and a diagnostic, never a refused connection or a refused startup.

Compatibility is decided by the declared ranges and the required capabilities.
Disjoint ranges give `protocol_incompatible`, a required capability the daemon does not offer gives `capability_missing`, and a differing directory pair gives `identity_mismatch`.
The directory pair is compared canonically, so a symlinked path is not a mismatch, and the refusal reports the paths as each side spelled them.
An application-version difference alone is diagnostic and does not refuse the connection.

A capability identifier names a method family or a behaviour the daemon will serve, and a client requires only what it cannot work without.
The list a build advertises is exactly the methods it serves: the two lifecycle methods followed by every method registered on the dispatcher, in method-name order, derived at handshake time rather than written out, so a method cannot be served without being advertised or advertised without being served.
A daemon started with the `test.operation` hook of `docs/daemon-operations.md` advertises that method too, which is the derivation working rather than an exception to it.
Requiring one this build does not have is a `capability_missing` at the handshake rather than a `-32601` at the first call, and an *optional* capability the daemon lacks is dropped from the connection's agreed set instead of refusing it.

The handshake happens once per connection, and a second `initialize` on the same connection is `-32600`.
The session state dies with the connection: it is never expired, reused, or transferred.

Any method other than `initialize` and the two lifecycle methods below issued before a successful `initialize` gives `not_initialized`, ahead of the method lookup, so an uninitialized client cannot probe which methods a daemon serves.
The refusal is per request rather than per connection: the connection stays usable and the `initialize` that should have come first still works on it.

## Method families

Methods are domain operations, and each one declares whether it is a query, a command, a long-running operation, or a client-side integration request.
The families, all of them reserved here and served over the phases of the migration:

- `state.*` for bootstrap and state diagnostics.
- `account.*` for listing, selection metadata, sync health, and account operations. This build serves `account.list` and `account.credentials`.
- `mailbox.*` for listings, counts, and mailbox metadata.
- `message.*` for listing, retrieval, search, selection, mutation, attachments, and browser materialisation. This build serves five mutations: `message.archive`, `message.delete`, `message.move`, `message.set_flag` and `message.set_read`, two invitation reads, `message.ics` and `message.invite`, and the attachment listing, `message.attachments`.
- `draft.*` for creation, parsing status, validation, recipient editing, reply, reply-all, forward, approval, discard, and attachment changes. This build serves the eleven methods of the draft slice and the mutation slice.
- `send.*` for immediate send, approved batches, invitations, outbox recovery, and the undo-send hold's countdown and cancellation. This build serves the eight methods of the send slice: `send.approved`, `send.cancel_hold`, `send.draft`, `send.hold_status`, `send.invite`, `send.outbox_discard`, `send.outbox_list` and `send.outbox_retry`, whose result types are `mp_protocol::send`.
- `sync.*` for quick sync, full sync, progress, and errors.
- `contact.*` for listing, ranking, rebuilding, statistics, and the vCard draft.
  This build serves `contact.rebuild`, `contact.search`, `contact.stats` and `contact.vcard_draft`; the rows are `{address, display_name, sent_to, sent_cc, received, first_seen, last_seen, score}`, `contact.search` answers `rebuild`, the `mp_protocol::contact::RefusedRebuild` of a build of a missing or stale index the cache guard refused (`null` otherwise), and `contact.vcard_draft` `{account, name, address, display_name}` writes a draft addressed to the contact, subject `Contact: <name>`, no signature, with the contact's vCard under the drafts directory's `_vcards/` attached, answering `mp_protocol::contact::VcardDraft` `{draft, vcf}`.
  Every write of an index is announced as `contact.changed`.
- `calendar.*` for agenda queries, invitations, RSVP, updates, and cancellations. This build serves `calendar.freebusy`, `calendar.list`, `calendar.rebuild`, `calendar.rsvp`, `calendar.set_visibility` and `calendar.view` ([The server calendar](#the-server-calendar)), and `calendar.reminders`, `calendar.dismiss_reminder` and `calendar.snooze_reminder` ([The calendar reminders](#the-calendar-reminders)).
- `event.*` for one event of the server calendar: `event.cancel`, `event.create`, `event.delete`, `event.get`, `event.respond` and `event.update` ([The server calendar](#the-server-calendar)).
- `signature.*` for list, read, create, rename, delete, and per-account default selection. This build serves six methods (`mp_protocol::signature`): `signature.list` `{account}` -> `{account, names, default}`, a query any configured account answers, store or not, the sorted names under `<config>/signatures/` and the account's default, `null` when it has none or its file is gone; `signature.read` `{name}` -> `{name, path, content}`, a query; and four commands, `signature.create` `{name}` -> `{name, path, content: ""}`, `signature.rename` `{account, old, new}`, `signature.delete` `{account, name}` and `signature.set_default` `{account, name|null}`, the last three answering `account`'s listing after the change. A refusal is `-32602` with `mp_core::signatures`' sentence; no method writes a signature's content, which is the editor's, on `path`.
- `hook.*` for the mail hooks of `[[accounts.hooks]]` (#0135). This build serves `hook.list`, `hook.replay` and `hook.test`.
- `sender.*` for the blocked senders (PERSO-261). This build serves `sender.block`, `sender.list` and `sender.unblock` ([The `sender.*` family](#the-sender-family)).
- `note.*` for the notes on mail a coding agent works through (PERSO-315). This build serves `note.clear`, `note.clear_done`, `note.done`, `note.export`, `note.get`, `note.handoff`, `note.list`, `note.set` and `note.set_many` ([The `note.*` family](#the-note-family)).
- `config.*` for safe reads, validation, updates, reload, account setup, authentication, and secret writes. This build serves ten methods: `config.add_account`, `config.cutover`, `config.get`, `config.init`, `config.oauth2_login`, `config.probe`, `config.reload`, `config.reset_secrets`, `config.set_password` and `config.validate`.
- `operation.*` for long-running operation status and cancellation.
- `diagnostic.*` for logs, health, and support information. This build serves five methods: `diagnostic.health`, `diagnostic.log_path`, `diagnostic.logs`, `diagnostic.store_gc` and `diagnostic.support_bundle`. The sweep is here rather than under a `store.*` family because there is no such family, which is the name `docs/parity-matrix.md` SYN-08 already carried.
- `daemon.*` for status and graceful lifecycle control.

`initialize` is the one method outside a family, because it runs before any family gate exists.

### Method kinds

Every method registered on the dispatcher declares a kind, and the kind fixes what its answer carries beyond `result`: a `revision`, which is the daemon state revision the call moved to, and `affected`, the resources whose cached copies the call invalidated (`account:work`, `mailbox:work/inbox`, `message:work/inbox/41`).
Both are daemon-side facts and do not appear in the JSON-RPC `result`; they are what the daemon fans out as `state.event` notifications, so a client that applied an event never has to guess which of its caches went stale.

- **Query** reads and changes nothing, so its answer carries no revision and no affected resource. `account.list`, `account.credentials`, `mailbox.list`, `mailbox.list_server`, `message.attachments`, `message.get`, `message.html`, `message.list`, `message.list_window`, `message.window_ids`, `message.ics`, `message.invite`, `message.list_server`, `message.search`, `message.thread`, `message.release_handle`, `calendar.list`, `calendar.view`, `event.get`, `operation.status`, `state.bootstrap`, `draft.list`, `draft.path`, `draft.preview`, `draft.validate`, `send.outbox_list`, `send.hold_status`, `contact.search`, `contact.stats`, `config.get`, `config.probe`, `config.validate`, `diagnostic.health`, `diagnostic.log_path`, `diagnostic.logs`, `hook.list`, `hook.test`, `sender.list`, `note.export`, `note.get`, `note.list`, `signature.list`, `signature.read`, `draft.attachments` and `draft.html` are the queries this build serves. The two `*.list_server` queries open a session on the account's mail server rather than reading the store, and are queries all the same: they write nothing, here or there.
- **Command** changes state at once, so its answer carries the revision the change moved the daemon to and at least one affected resource. A command that changed nothing observable is a query, and a command with an empty `affected` would leave every client stale with no event to fix it. `operation.cancel`, `config.reload`, `config.set_password`, `config.add_account`, `config.init`, `config.reset_secrets`, the five `message.*` mutations (`message.archive`, `message.delete`, `message.move`, `message.set_flag`, `message.set_read`), `send.outbox_discard`, `send.cancel_hold`, `sender.block`, `sender.unblock`, the six `note.*` writers (`note.clear`, `note.clear_done`, `note.done`, `note.handoff`, `note.set`, `note.set_many`), the four `signature.*` writers (`signature.create`, `signature.delete`, `signature.rename`, `signature.set_default`), `contact.vcard_draft`, `calendar.set_visibility`, `calendar.dismiss_reminder`, `calendar.snooze_reminder` and the nine `draft.*` writers are the commands this build serves; a reload that reconciled nothing is the one case with an empty `affected`, and it still announces itself with a `config.changed` event.
- **Operation** runs long enough to be worth cancelling and observes a cancellation token. `sync.quick`, `sync.full`, `sync.watch`, `message.fetch`, `message.list_conversations`, `message.list_stream`, `message.search_server`, `send.approved`, `send.draft`, `send.invite`, `send.outbox_retry`, `contact.rebuild`, `calendar.freebusy`, `calendar.rebuild`, `calendar.rsvp`, `event.cancel`, `event.create`, `event.delete`, `event.respond`, `event.update`, `diagnostic.store_gc`, `diagnostic.support_bundle`, `config.cutover`, `config.oauth2_login` and `hook.replay` are the operations this build serves, and the `test.operation` hook registers one more. Cancelling is the method's own answer, `operation_cancelled` (`-32008`) with `{operation_id}`, never a cancellation imposed on it from outside: a method that has already committed a write reports the write rather than being reported as cancelled behind its own back.
- **ClientIntegration** is work only the client's process can do, such as opening a browser or revealing a file. The daemon answers with the instruction and the client carries it out.

A method also declares `since`, the first protocol version that served it, which is never below `1`, and `cancel_scope`, one of `durable` or `client_scoped`, which says what a disconnect of the calling connection does to the work the call started.
`durable` is the default and what a method that never thought about cancellation means: the work outlives the client that asked for it.
A method declares `client_scoped` when its work has no reason to continue once the client that wanted the answer is gone.

`initialize`, `daemon.status` and `daemon.stop` declare no kind, because they are not dispatcher methods: they are lifecycle surface answered by the connection itself, ahead of the handshake gate and outside the domain.

### Lifecycle methods

`daemon.status` and `daemon.stop` are the two methods reachable **before** the handshake.
They are lifecycle surface rather than domain surface, they touch no account data, and the exemption is what lets `mp daemon status` describe a daemon whose protocol range it cannot negotiate and `mp daemon stop` end one.
Every other method, known or unknown, is gated.

`daemon.status` takes `{}` and returns:

```json
{
  "instance_id": "1f0c…",
  "app_version": "0.9.0",
  "protocol": {"min": 1, "max": 1},
  "pid": 40321,
  "started_at": "2026-01-01T09:12:44.512Z",
  "data_dir": "/home/alice/.local/share/mailypoppins",
  "config_dir": "/home/alice/.config/mailypoppins",
  "accounts": [{"name": "work", "state": "opening", "stuck_turn": null}],
  "connections": [{"connection": 7, "client": "tui", "events": 0, "bytes": 0, "overflowed": false}],
  "stopping": false
}
```

The fields are the daemon's own `daemon.json` metadata plus the live account list, so a client comparing them against its own paths learns whether it is talking to the daemon it meant to.
`stopping` turns `true` once the daemon has accepted a stop: it still answers `daemon.status` and refuses every handshake with `-32009`, so a start that meets it waits for it to go instead of counting it as running (PERSO-176); a daemon that predates the key is taken as running.
`accounts` lists the configured accounts, and a state is one of `opening`, `ready`, `blocked`: `opening` while its runtime is still starting, then whichever the runtime reported (`blocked` covers both a lock held elsewhere and an account with no local store yet).
The shape does not change with the opt-in, only which states appear in it.
`stuck_turn` is `null` unless one operation has held the account's turn past the watchdog's threshold (15 minutes at the default body budget, see the turn's watchdog in `docs/daemon-operations.md`), and then `{operation, since, held_secs}` (`mp_protocol::daemon::StuckTurn`): what holds it in words (`the drafts reconcile`, `the sync body of a Full tick`), when it took the turn as RFC 3339, and for how many seconds (PERSO-394); a daemon that predates the member omits it, and a client reads its absence as `null`.
`connections` lists every connection that has bootstrapped, in connection order, with its outbound event queue (`mp_protocol::daemon::ConnectionQueue`): `connection` is the id its `state.bootstrap` answered, `client` the kind its `initialize` announced, `events` and `bytes` what is queued for it and not yet written, and `overflowed` whether the queue overflowed and the daemon is dropping domain events for it until it bootstraps again (PERSO-221).
A client that reads keeps its queue empty, so a queue that holds events, or one that overflowed, is the client that has fallen behind; a connection that never bootstrapped is fed no events and is not listed, which leaves out the `mp daemon status` asking.
A daemon that predates the member omits it, and a client reads its absence as no connections.
`mp daemon status --json` prints this object with a leading `"running": true`, or the same keys with null values and `"running": false` when nothing answers.

`daemon.stop` takes `{grace_secs?}` and returns `{stopping: true, grace_secs, pending}`.
`grace_secs` is how long the daemon may spend settling work that is already running: absent means the default of **10 seconds**, and an explicit `0` means no waiting at all.
`pending` is what is still live once the holds are cancelled, each entry the `operation.status` object the bootstrap snapshot's `operations` array carries, in start order, so a client that lists what a shutdown is about to cut short renders it with the code it already has.
The response is written and flushed before the grace begins, so the caller always learns the daemon accepted the request and what it is going to do.

The sequence behind it is fixed, because every clause of it is observable:

1. mark shutting down: from here every method but `daemon.status` and a repeated `daemon.stop` is `-32009`, `initialize` included;
2. cancel every armed undo-send hold, publishing `send.hold_cancelled`, leaving the drafts `approved`;
3. publish `daemon.shutting_down` to every bootstrapped connection;
4. answer the `daemon.stop` with the effective grace and what is still live;
5. wait up to the grace for those operations to settle, cancelling whatever is left;
6. stop the watchers and the account runtimes, releasing the engine locks;
7. send `daemon.stopped` on the connection that asked, and close every connection;
8. unlink its own socket, `daemon.pid` and `daemon.json`, and exit 0.

A hold is therefore never in `pending` or in `unsettled`: step 2 is ahead of step 4, because a daemon that sat out the remaining seconds and then sent would send mail nobody could stop any more, the client that would have cancelled it losing its socket in the same second.
With nothing live at step 4 the daemon does not enter the grace at all: the grace is a ceiling and never a sleep, so stopping an idle daemon costs what it always did.

A second `daemon.stop` during the sequence is answered rather than refused, with the grace and the pending list the first one settled: a service manager and a user may both ask, and neither asked for an error.
SIGTERM and SIGINT run the same eight steps with the default grace, so a unit stopped by its manager is stopped as gracefully as one stopped by hand; the only step a signal skips is the report, which has no connection to travel on.

### Bootstrap

`state.bootstrap` takes `{}` and hands over the whole state a client mirrors, plus the revision it was captured at, as one serialised operation:

```json
{
  "instance_id": "1f0c…",
  "revision": 4217,
  "capabilities": ["state.bootstrap", "account.list"],
  "connection": 7,
  "snapshot": {
    "accounts": [{"name": "work", "state": "opening", "sync_health": {"state": "unknown", "reason": null, "at": null}}],
    "mailboxes": {"work": [{"role": "inbox", "slug": "inbox", "label": "Inbox", "total": 0, "unread": 0, "badge": 0}]},
    "drafts": {"work": [{"id": "d-one", "path": "/home/alice/.local/share/mailypoppins/accounts/work/drafts/angebot.md", "to": "robin@example.com", "subject": "Angebot", "status": "draft", "valid": true, "ready": true}]},
    "outbox": {"work": {"queued": 0, "failed": 0}},
    "holds": [],
    "operations": [],
    "diagnostics": []
  }
}
```

`capabilities` is what **this connection** agreed on at its handshake, not the daemon's whole list: a client acts on what it may use, and the offer is already in the `initialize` result.
`revision` is never `0`, which the client keeps as its own pre-bootstrap sentinel.
`connection` is the daemon's id of this connection, never `0` and unique for the life of the daemon process; a client keeps it to recognise a `calendar.reminder` that names this connection as its presenter (`presenter_connection`, "The calendar reminders").

`mailboxes`, `drafts` and `outbox` carry one key per listed account, always, so a client indexes them by account name without a null check.
A daemon with no configured account answers an empty `accounts` array and three empty objects.
`diagnostics` carries the daemon's health checks that are **not** `ok`, in the order `diagnostic.health` reports them, each entry being that report's `checks` item verbatim: `{name, status, detail}`.
A healthy daemon answers an empty array.
It is the checks that are not `ok` rather than all of them because a client renders this as a complaint list, and a daemon that handed over six passing checks would make every window open with six lines saying nothing happened.
`operations` lists every long-running operation the daemon has not settled, in start order, each entry being an `operation.status` result, so a client that bootstraps while work is in flight learns about it without having been there when it started.
`holds` is the same for the undo-send windows: every hold the daemon is counting down, in arm order, each entry the `HoldStatus` the `send.hold_*` events and `send.hold_status` carry, so a client launched mid-window renders the countdown and can press `U` on it.
Both are empty on a daemon with nothing running, which is what a client that bootstraps during a shutdown sees: by the time it is told anything, the holds have been cancelled.

A draft row carries `{id, path, to, subject, status, valid, ready}`, the same fields the `draft.changed` event carries less its content `version`, so the reducer a client writes is "replace the row with the payload" rather than a projection it has to keep in step.
`id` is the `id:` frontmatter field, or the file stem when the file has none; `path` is absolute, because a GUI opens a draft by path; `to` is `null` for a draft with no recipient yet.
Two files of one account carrying the same `id` are one row, describing the file `draft.list` keeps (the newer, ties to the smaller path) and reports beside the other in `collisions` (PERSO-222); `draft.approve` acts on that file, removing it hands the row to the other, and `state.remove` comes only once no file carries the id.
`valid` is "the file parsed" and `ready` is "it would send", which are two axes: a draft with no subject parses perfectly and is not sendable.
A draft that does not parse stays a row with `valid: false`, `status: "invalid"`, `to: null`, `subject: ""` and `ready: false` (#0080): `"invalid"` is not a draft status a file can spell, and that is the point, since nothing read a status out of a file that would not parse.
A row may also carry `server`, `{state, synced_at}`, where the draft stands against its copy in the account's server Drafts folder (PERSO-139): `state` is `local` (the account's mirror is off, or a file written outside mp has no `server_message_id` yet), `pending` (a push is owed: the file changed since its copy was written, or the daemon created the draft and has not pushed it yet), `synced`, `conflict` (the draft and the server both changed and a conflict copy holds the local text, or this row is that copy) or `failed` (the push was refused past its retry budget), and `synced_at` is the RFC 3339 time the two last agreed, `null` when they never did.
The member is absent until the account's runtime has read its mirror state, and absent from every row of a daemon that predates it, so a client reads its absence as "nothing known" rather than as `local`.
The watcher derives it from the file and the mirror state the runtime hands it after every drain, so a push that lands reaches clients as a `draft.changed` with `synced`, and a save as one with `pending` until the push that follows it lands.
A push parked `failed` stays `failed` until a later push of the same draft succeeds; the drain that parked it also publishes `mutations.rolled_back`, as for any refused op.

An account's `state` is one of `opening`, `ready` or `blocked`, and it reports the runtime rather than the store: it answers "has this account's runtime come up", where `account.list`'s `state` answers "can I read this account's store on disk".
The two are deliberately different questions.
An account is `opening` in a snapshot taken before its runtime came back and converges by event afterwards.
For an `opening` account all counts are `0` and the draft list is empty, exactly as the TUI presents an account it has not opened yet; readiness arrives afterwards as an ordinary event.
`sync_health` is an object `{state, reason, at, given_up?}` whose `state` is `unknown`, `ok` or `failed`.
It reflects the account's last completed pass at bootstrap time: `failed` when that pass carried an `error`, `ok` when it did not, and `unknown` until one has finished, which is what a fresh daemon reports.
`reason` is that `error` verbatim for a failed pass and `null` otherwise; `at` is when the daemon noted the pass, RFC 3339 with the daemon's offset, and `null` while the state is `unknown`.
Both keys are always present, so a client that starts after a failed pass marks the account with the error and the time as one that saw the `sync.completed` would.
It is a projection of the daemon's `last_sync` ledger read at capture, not a reduction of a change: a completed pass takes a revision for its `sync.completed` event and moves nothing a revision describes.
A client keeps the field current from `sync.completed` events after the bootstrap, not from a revisioned change to it.
The ledger is read under the same gate a pass is noted under, so the two agree: a `sync.completed` at or below the captured revision is already in `sync_health`, and one above it arrives as the event.
`given_up` (PERSO-334) is the list the last `sync.completed` that ran carried, kept across a failed one, and absent when empty or from a daemon that predates it; its entries are described under [`sync.completed`](#synccompleted).

The ordering rule is the reason a bootstrap is one serialised operation.
The daemon registers the connection as a subscriber **before** it captures the snapshot, so every change committed from the registration onwards is already queued; a register-last daemon loses exactly the changes that land between the capture and the start of queuing.
The client initialises its watermark to the reported revision and silently drops every event at or below it, which is what makes register-first safe: an event for a change the snapshot already carries is recognised as redundant instead of applied twice.
The drop is silent by design, because a correct daemon queues that event in the first place and a `duplicate` marker on the wire would be a shape carried for nothing.
Together the two rules give the invariant: a change made anywhere around a bootstrap reaches the client either as one delivered event or as part of the snapshot, never as two applications and never as none.

`state.bootstrap` is a query and sits behind the handshake gate like every other domain method: called before `initialize` it is `not_initialized`, and the connection stays usable.
Bootstrapping twice on one connection is allowed and is what a client does after a gap, a resync request or an instance change.

The whole result is typed as `mp_protocol::state::Bootstrap` since P5-U2, so a client decodes one answer into one value (`serde_json::from_value::<Bootstrap>(result)`) rather than indexing a map with string literals.
An account `state` and a `sync_health.state` are enums there, because both are closed sets this protocol version fixes and a client branches on them; every collection defaults, so a section a client does not read yet cannot stop it from starting.
The three projections are typed with the shapes their other carriers already use: a `holds` entry is `mp_protocol::send::HoldStatus`, an `operations` entry is `mp_protocol::operation::OperationStatus` (the `operation.status` result), and a `diagnostics` entry is `mp_protocol::diagnostic::HealthCheck` (a `diagnostic.health` `checks` item).
An operation's `state` and `scope` and a check's `status` are closed enums like the two above, so a snapshot carrying a word outside them does not decode.
The daemon still renders the object by hand in `src/daemon/state/snapshot.rs`, which owns the state these are a projection of, but builds the three projections from those protocol types, so the snapshot and the methods that answer the same shapes cannot drift apart.

### Read-only methods

`account.list`, `mailbox.list`, `message.get`, `message.list`, `message.search` and `message.thread` are the read-only domain methods.
All of them take the store path the CLI takes (`store::read`) and none acquires the account's `EngineLock`: the daemon does not become an account's engine before Phase 5, so a running TUI or `mp sync` keeps the lock while the daemon answers reads beside it.
No read result names a file: a client that cannot open the store must not be handed a path into it, which is the dump's own contract (`docs/dump-allow-list.md`) applied to every one of them.

`account.list` takes `{}` and returns:

```json
{"accounts": [{"name": "work", "default": true, "backend": "imap", "state": "ready", "calendar_only": false}]}
```

It reports the configuration, not the runtimes: every `[[accounts]]` entry of `config.toml`, in the file's order, which is the order an `-A`-less command already treats as authoritative.
`default` is true for the first configured account and no other, because the CLI has no other notion of a default.
`backend` follows `auth_method` alone, `graph` for Graph and `imap` for everything else, and is independent of `state`.
`calendar_only` is true for an account whose one server is its calendar's (PERSO-318): no IMAP, SMTP or Graph mail and a calendar backend, so its pass is the calendar sync alone, which a cancel does not cut short; a client reads an absent member as `false`.
`state` is decided on disk: an account whose store exists and opens is `ready`, and one with no store yet is `blocked`, since it cannot serve a read until `mp sync` writes one.
This build never reports `opening` here: nothing on this path is asynchronous, so no account is ever between states, which is why the same account is `opening` in a bootstrap snapshot and `ready` or `blocked` in this answer.
The two report different things, the runtime and the store on disk, and the bootstrap section above says which is which.

That `state` is probed read-only: the daemon opens the store file with `SQLITE_OPEN_READ_ONLY` and checks the schema stamp and the required tables, rather than going through `Store::open`, which creates a missing store and rebuilds a corrupt one.
Asking which accounts exist may not create or destroy a cache, so a file that fails the probe is `blocked` and is left exactly as it was found.

`account.credentials` takes `{"account": str?}` and answers whether each account's secrets are stored, never what they are:

```json
{"accounts": [
  {"account": "work", "auth_method": "password", "smtp_password": true, "imap_password": false, "token": null, "missing_scopes": [], "rejected_logins": ["smtp"]},
  {"account": "exchange", "auth_method": "graph", "smtp_password": null, "imap_password": null, "token": "expired", "missing_scopes": ["Calendars.ReadWrite"], "rejected_logins": []}
]}
```

It lists every configured account in the file's order, or the one `account` names; an unknown name is `-32005`.
`smtp_password` and `imap_password` say whether `smtp-password-<account>` and `imap-password-<account>` are in the secrets backend, `null` for any account but a password one; `imap_password` is the IMAP key alone, and a client says "falls back to smtp" itself from the two booleans.
`shared_password` (PERSO-297) is whether the IMAP and SMTP logins use one password: no IMAP password is stored, no SMTP one is, or the two are equal, compared in the daemon; a client names `mp config set-password -A <name>` without a kind when it is true, reads an absent member as `false`, and it is `null` for any account but a password one.
`token` is `valid`, `expired`, `invalid` (a cache file that does not decrypt or parse) or `not_cached` for a `graph` account, and `null` for any other.
`missing_scopes` lists, by short name, the scopes the account's server calendar needs and its token was not granted: `["Calendars.ReadWrite"]` for a `graph` account whose calendar is Graph's and whose token predates the calendar scope (PERSO-200), which a new sign-in fixes; it is `[]` for every other account and for one with no readable token, whose `token` already asks for a sign-in.
`rejected_logins` lists the account's logins whose refusal by the server is on the daemon's list (PERSO-296), in the order `imap`, `smtp`, `graph`, `ews` (the Exchange Web Services login of an EWS calendar, PERSO-256), `caldav` (the login of a CalDAV calendar, PERSO-257): the daemon does not log in again with that password, or refresh with that refresh token, until the hold ends (2 minutes after a password's first refusal in a row, 10 after its second, an hour after any later one, counted over every login presenting the same user name and password, the account's IMAP and SMTP logins on two hosts and another account logging in as that user included; an hour for a Graph sign-in; one dial at a time once a hold ends; a successful login with the password ends the row for all of them), or until `config.set_password` stores a password, `config.oauth2_login` signs the account in again, or the user starts what needs the login (a sync for `imap` and `graph`, a send for `smtp` and `graph`, each ending the hold of the password that login dials with only); `imap` and `smtp` are a password account's, `graph` a Graph account's whose refresh Entra answered with `invalid_grant`, a client reads an absent member as `[]`, and a client that names one login names the first; a login held only because the account's other login was refused the same password is listed once it was attempted within the hold.
An account whose config still names the retired `auth_method = "oauth2"` reports that word and `null` for all three.
No value, length, prefix or key name travels.
It is a query of its own rather than a field of `config.get`, which stays contracted never to look a secret up: a settings screen asks this question, and every configuration read would otherwise be a secret read.
A backend with nothing stored yet answers every password absent; one that cannot be opened at all is `-32603`, because "not set" would then be a guess.
The types are `mp_protocol::account::{AccountCredentials, AccountCredential, TokenState}`; `mp config show` and the desktop's Settings cards render it.

`mailbox.list` takes `{"account": str, "ignored"?: bool}` and returns one account's sidebar hierarchy:

```json
{
  "account": "work",
  "mailboxes": [
    {"role": "inbox", "slug": "inbox", "label": "Inbox", "server": "INBOX", "policy": "sync", "total": 214, "unread": 7, "badge": 214},
    {"role": "drafts", "slug": "drafts", "label": "Drafts", "server": null, "policy": "sync", "total": 2, "unread": 0, "badge": 2},
    {"role": "junk", "slug": "Junk Email", "label": "Junk", "server": "Junk Email", "policy": "status-only", "total": 120, "unread": 7, "badge": 120}
  ]
}
```

The order, the roles, the slugs and the labels are the bootstrap snapshot's `mailboxes` entry for that account, from the one hierarchy every client reads (`crate::catalogue::sidebar`), so two answers about one account cannot disagree about which mailboxes it has.
The hierarchy is the account's mailbox catalogue (#0141): the four fixed rows Inbox, Drafts, Sent and Archive, then every folder the server lists that the daemon does not ignore, in the order trash, junk, the configured `extra` folders, the other synced folders by name, the counts-only folders by name.
`role` is one of `inbox`, `drafts`, `sent`, `archive`, `trash`, `junk`, `other`; `slug` is the store key a client addresses in `message.list`; `label` is what a sidebar prints.
`server` is the folder's name on the server, `null` for the local Drafts view and for a role the account has no folder for.
`policy` is `sync` or `status-only` (an `ignore` folder is not a row unless `ignored` is `true`, which appends every ignored folder of the last listing after the sidebar's rows, with role `other`, policy `ignore` and zero counts, for `mp config show`): a `status-only` folder's `total` and `unread` are the counts the last tick's `STATUS` read from the server, since its store holds at most the newest few messages, and a client that sums an account's mail counts the `sync` rows alone.
Both members default when absent, `null` and `sync`, so a client reads an older daemon's answer.
A tick that lists a folder the server just created re-seeds the account's hierarchy and announces the new row with a `state.invalidate` of `mailbox:<account>/<slug>` even at zero counts, and a folder the server stopped listing goes with a `state.remove` of the same resource; a client re-reads the hierarchy on either.
Drafts are listed here and refused by `message.list`, exactly as the sidebar lists them and the message listing does not.
`total` is every message the mailbox holds, the count the sidebar shows, with the Drafts row counted from the draft index because drafts are not message rows.
`unread` is how many of them the server has not flagged `\Seen`, and is `0` for Drafts, which have no read state.
`badge` is what the sidebar prints beside the label, which is `total` in this build.
`mailbox.list` opens the account's store once and reads every mailbox's `total` and `unread` in one grouped query; the Drafts row's total comes from the draft index instead.
An unknown account is `account_unknown` and a configured account with no readable store is `account_not_ready`, the same two refusals `message.list` makes.

`mailbox.list` also takes `"messages"?: {"limit": u32|null}` and, read only beside it, `"mailbox"?: str|null`: the request `mp mail list` makes, answering in one round trip what took a `mailbox.list` and then a `message.list` per mailbox.
With `messages` the answer is the listings rather than the hierarchy, and the store is not counted:

```json
{
  "account": "work",
  "listings": [
    {"mailbox": "inbox", "label": "Inbox", "total": 214, "messages": [{"id": 3141, "uid": 1}]}
  ]
}
```

`mailbox` names one mailbox the way `message.list`'s does (store key, then label, then server name) and is refused with `message.list`'s `-32602` when the account has no such mailbox; without it every mailbox of the hierarchy but Drafts is listed, in the hierarchy's order.
Each listing is `message.list`'s answer for its mailbox under `limit`, without `account`, with the row's `label` beside it; `ignored` is not read with `messages`.
A daemon older than the member ignores it and answers the hierarchy, which a client tells apart by the missing `listings` and completes with a `message.list` per mailbox, so a new client costs an old daemon the requests it always did.
The combined answer is one frame under the 16 MiB response cap (`mp_protocol::MAX_RESPONSE_BYTES`), and the daemon serialises every listing before it checks the cap.
An account whose listings together pass the cap therefore fails as a whole: the answer is `frame_too_large` (`-32004`) with `{limit, seen}` on the request's id, and carries no listing.
`mp mail list` then asks again the older way, a plain `mailbox.list` and one `message.list` per mailbox, each of which has only its own mailbox to fit.

`message.list` takes `{"account": str, "mailbox": str, "limit": u32|null}` and returns:

```json
{
  "account": "work",
  "mailbox": "inbox",
  "total": 2,
  "messages": [{
    "id": 3141,
    "uid": 1,
    "message_id": "<Bericht@example.com>",
    "from": "Ivana <ivana@example.com>",
    "to": "alice@example.com",
    "cc": null,
    "reply_to": null,
    "bcc": null,
    "subject": "Bericht",
    "date_sort": "2026-07-02T11:57:30",
    "date_display": "Thu, 2 Jul 2026 13:57:30 +0200",
    "flags": {"seen": true, "answered": true, "forwarded": true, "flagged": false},
    "has_attachments": true,
    "is_invite": false,
    "selector": "mp://work/inbox/Bericht@example.com",
    "note": "open"
  }]
}
```

The row is `mp_protocol::listing::MessageListRow`, so a client decodes a listing into a typed value instead of indexing a map with string literals; `message.search`'s hits are the same row plus the `mailbox` they were found in.

`mailbox` accepts a role, a slug or a sidebar label, exactly as `mp mail list --mailbox` does, and the answer echoes the resolved id rather than the spelling that was sent.
The order is the store's, `date_sort DESC, id DESC`, the same rows `mp mail list` and the TUI list show.
`message_id` is verbatim as ingest stored it, angle brackets included; `from`, `to`, `subject` and `date_display` travel as `""` when the header was absent, because the shape says `str`.
`cc`, `reply_to` and `bcc` are `str|null` instead: a client renders each of them only when the message carried one, and a flattened `""` would make an absent Cc indistinguishable from an empty one.
The two dates are both carried because neither can be derived from the other: `date_sort` is `mp_core::parse::resolve_date`'s UTC sort key, so every stack orders the same way, and `date_display` is the `Date:` header as the store holds it, which is the column a listing prints.
`flags` carries the four axes of the store, `\Flagged` included since P5-U4, because the star is a marker of its own in a list rather than a state of the read/answered/forwarded axis.
`is_invite` says the row carries an iMIP payload, which is what draws the badge without reading a blob.
`id` is `messages.id`, the synthetic row key: it is the identity a TUI holds for a listed row and the address `message.get` takes back as `row_id`.
It is per store and per session, it survives no store rebuild, and a client that persisted one would be naming a row that may since have become another message.
`selector` is the canonical `mp://<account>/<mailbox>/<key>` of the row, rendered daemon-side by `Selector::for_listed`, so a client copies it to a clipboard without a store read (`RD-07`).
A row whose mailbox holds another row under the same `Message-ID`, stored with or without its angle brackets (PERSO-247), carries the selector of its own copy, `mp://<account>/<mailbox>/<key>/<uid>`, whether or not the twin is in the answer, so two copies never share one selector (PERSO-244); `message.search` hits, `message.thread` members, the streamed rows, a conversation's `latest` and a resolved `message.search_server` hit follow the same rule, and so does every answer that names one stored row: `message.get`, `message.attachments`, a mutation's, `message.fetch`'s, the `source` of `draft.reply` and `draft.forward`, a sent draft's `sent_copy`, an invitation event's `source` and a hook's payload (PERSO-340).
It goes on the row rather than behind a `message.selector` query, because the daemon already had the string in hand when it built the row and a query per keypress would be a round trip to learn something the listing could have said.
A client could compose it from `message_id`, the answer's `mailbox` and its own account name, since `mp_core::selector` is a shared module; it may not, because that is a second implementation of the percent-encoding and of `message_key`'s normalisation, and `tests/cli_selector_contract.rs` pins only the CLI's spelling.
The one join a client makes is `message.list_window`'s: it joins the two daemon-issued parts, the answer's `selector_prefix` and a row's `key`, and nothing else.
The cost is one key per row: P6-U10 measured a warm listing of 5 000 rows at 94 ms with fourteen keys, and this is the fifteenth, about forty bytes of ASCII, paid once per listing rather than once per copy.
`note` is the state of the note on the message (`open`, `handed_off` or `done`, [The `note.*` family](#the-note-family)), absent when it has none, so a list draws the note glyph beside the star without a second call (PERSO-315).
A note is held by the message's account and `Message-ID`, whatever mailbox holds it, so every copy carries it: the Inbox and the Sent copy, a copy under a label, and both copies of a `Message-ID` held twice in one mailbox.
The streamed rows, a conversation's `latest`, `message.search` hits and `draft.list` rows carry it too, a `draft.list` row by its draft id; a conversation row carries the most pressing among its members' notes and a `message.thread` member its own.
The daemon reads `<data_dir>/notes.json` once per listing for it, and a file that does not read marks no row and logs why rather than refusing the listing.

`total` is how many messages the mailbox holds and ignores `limit`: it is the "In the store: N" of `mp mail list`.
An absent `limit` and `limit: null` both mean every message; `limit: 0` means none, since `null` already spells "all" and a number may not mean the opposite of itself.
An empty mailbox of a ready account is an empty listing, not an error.

`limit: null` is the small-mailbox path.
The whole answer is one frame, so a mailbox past about 34 000 rows of about 488 bytes each breaches the 16 MiB response cap (`mp_protocol::MAX_RESPONSE_BYTES`).
The daemon serialises the answer before it checks the cap, and answers `frame_too_large` (`-32004`) with `{limit, seen}` on the request's id instead of a listing.
A client that lists a whole mailbox for a list view calls `message.list_stream` ([The streamed listing](#the-streamed-listing)), which carries the same rows in 1 MiB chunks; `limit: null` stays accepted, with its cap, so an older client keeps working on every mailbox it could already open.
A client that draws a part of a mailbox at a time calls `message.list_window` ([The windowed listing](#the-windowed-listing)), whose answer holds at most 1 000 rows.
`mp mail list`, whose `-n` caps each mailbox, and the `envelope` projection of `mp util dump-mailbox` stay on `message.list`.

`mp mail list` renders from the wire alone: it opens no store of its own, and a client that never had one prints the same listing.

`projection` selects what a listing carries. It is `"list"` by default, which is the shape above; anything other than `"list"` or `"envelope"` is `-32602`.

`projection: "envelope"` takes `{"account": str, "mailbox": str|[str]|null}` and returns the envelope records `mp util dump-mailbox --json` prints:

```json
{
  "account": "work",
  "records": [{
    "account": "work",
    "mailbox": "inbox",
    "message_id": "<Bericht@example.com>",
    "from": "Ivana <ivana@example.com>",
    "to": "alice@example.com",
    "cc": null,
    "subject": "Bericht",
    "date_sort": "2026-07-02T11:57:30",
    "flags": ["answered", "seen"],
    "attachments": [{"name": "notes.pdf", "size": 14}],
    "invite": false,
    "thread": "<Bericht@example.com>"
  }]
}
```

The records are `dump::EnvelopeRecord`, so the client re-serialises them with `dump::to_ndjson` and the NDJSON ordering contract, the field order and the null handling stay in the one module that already owns them.
The projection is per account and covers every selected mailbox in one answer, because the dump's sort key is `(account, mailbox, date_sort, message_id, subject, uid)` and a client that merged per-mailbox answers would be re-implementing it; the client's only ordering duty is to call the accounts in ascending name order.
`mailbox` accepts a name, an array of names (the repeatable `--mailbox`) or `null`/absent for every listable mailbox, matched against the mailbox id and its sidebar label case-insensitively.
A name that is not one of the account's mailboxes selects nothing rather than failing, exactly as `dump::collect_records` treats an unmatched filter: a filter narrows a dump, it does not assert anything about it.
A storeless account is `account_not_ready` here as everywhere else, and the *client* turns that into "no records" for the dump, because `collect_records` skips an account it cannot open rather than refusing the run.

`message.get` takes `{"account": str, "id": str}`, `{"account": str, "row_id": i64}` or `{"account": str, "selector": str, "mailbox": str|null}`, plus `body: bool`, and returns the record `mp mail show --json` prints (`read_cmd::ShownMessage`):

```json
{
  "selector": "mp://work/inbox/Bericht@example.com",
  "account": "work",
  "mailbox": "inbox",
  "message_id": "<Bericht@example.com>",
  "from": "Ivana <ivana@example.com>",
  "to": "alice@example.com",
  "cc": null,
  "subject": "Bericht",
  "date": "Thu, 2 Jul 2026 13:57:30 +0200",
  "flags": ["read", "answered"],
  "invite": false,
  "attachments": [{"name": "notes.pdf", "size": 14}],
  "body": "der quarterly ledger ist beigefügt\n"
}
```

The result *is* that record, field for field, and the text answer is `read_cmd::render_show` over the same one, so a client that received the payload prints either answer without opening a store and the JSON answer is the payload re-serialised rather than a second projection that could drift from it.
HTML-only mail reads as the flattened text ingest derived, never as markup.

A message is addressed by exactly one of `id`, `row_id` and `selector`; naming none and naming more than one are both `-32602`.
`id` is the `"<mailbox>/<uid>"` of the handle methods, taken literally, because a GUI holding a listed row has no selector to spell.
`row_id` is the `id` a `message.list` row carries, for a client whose held row is named by it and by nothing else: the TUI's preview is such a client, and re-deriving a `"<mailbox>/<uid>"` on every cursor move would make it carry a second identity for the same row.
A `row_id` no message has is `-32602` like every other address that names nothing.
A server-search hit with no row is a fourth address, `hit: {message_id, mailbox}`, the one `message.fetch` and `message.materialise_eml` take and never beside the other three (PERSO-155).
A hit the store has caught up with is that row's record; any other is read from the server's copy, downloaded as `message.materialise_eml` downloads it and parsed as a sync parses it, and answers the record a stored row of that mailbox would print, under the selector a fetch would land it as, with the parsed parts in the order `message.materialise_attachment` takes them.
Nothing is ingested, so the hit stays a hit; its failure is `-32603` with `{account}`.
The daemon keeps the last few server copies it downloaded for two minutes, by account, mailbox and `Message-ID` (`src/daemon/server_copies.rs`), so a hit's record, each of its parts, its view, its `.eml` and its forward share one download; a configuration swap that removes or changes the account drops its copies.
`selector` is the grammar `mp mail show` takes from a user (`<message-id>`, `<mailbox>/<message-id>`, `mp://<account>/<mailbox>/<message-id>`, and either form that names its mailbox followed by `/<uid>` for one of two copies sharing a `Message-ID` there, PERSO-239), resolved daemon-side the way `resolve_received_arg` resolves it, with the optional `mailbox` narrowing it exactly as `mp mail show --mailbox` does: the resolution needs the store the client no longer has.
Which *account* a selector names stays a client-side decision, because `Selector::parse` needs no store.
An unknown uid, a malformed id, a mailbox the account does not have and a selector that resolves to nothing are all `-32602`, in the resolution's own words, so a routed `mp mail show` reports what the pre-daemon one reported.
A selector whose mailbox is the drafts, by its own mailbox segment or, when it has none, by `mailbox: "drafts"`, is `-32602` with the refusal every received method gives a draft, followed by the commands that read a draft: `mp <selector>` previews it, `mp draft path <selector>` prints its file and `mp draft list` lists the drafts (PERSO-316).
That refusal comes after the account check and before the store check, so an unknown account is still `-32005`, while an account with no store, or one whose store the daemon is still opening, gets the refusal rather than `-32006`: no sync makes a draft readable through `message.get`.

`body` defaults to `true` and its absence is not its nullity: with `body: false` the key is gone from the result, and with the default it is present and `null` when the row has no text body.
A row whose body blob the retention sweep evicted gets it back first (PERSO-205): from the raw message or the HTML the row keeps, at once, else from the server's copy of that one message through the same recent copies, stored again when it hashes to the row's `body_blob`.
The server leg does not hold the answer, since the daemon answers a connection's requests one at a time and a reader's other calls would wait behind it: `body` is `null` and `body_pending` carries the sentence a reader shows meanwhile, while a task of the daemon's own asks the server.
When that fetch is over, stored or failed, the daemon publishes `message.body_fetched` `{account, row_id}`, a lifecycle event, and a client showing the row reads `message.get` again.
The outcome is remembered for a minute, so that re-read, and any selection of the row in that time, is answered at once without asking the server again.
`wait_for_body: true` (default `false`) makes the answer wait for the fetch instead, which `mp mail show` sends because a one-shot command has nothing else to show.
When neither source answers, `body` is `null` and `body_unavailable` carries the sentence a reader shows in its place; both keys are absent from every other record.
`mp mail show` prints that sentence, or its "no text body" line for a `null` without one, so collapsing the two would make a message with no text indistinguishable from a body that could not be had.
`body_limit` (optional, a non-negative integer or `null`, else `-32602`; `null` means no limit) caps the body at that many bytes, for a preview pane that shows a head of it: the TUI's preview asks for 64 KiB, so a cursor move onto a 10 MiB message moves a pane's worth of text.
The cut is made on the text a reader sees and never splits a character; it ends after the last whole line inside the cap unless that line ends in the first half of it (`mp_core::body::cut_for_preview`).
A cut body comes with `body_truncated: true`, a key absent from every other record; without `body_limit`, which is every older client and every reader of the whole message, the body is whole.
`note` (optional, default `false`) adds the note on the message as `note.get` answers it, `note: Note|null`.
It exists so a reader opening a noted message sends one request where it sent a `message.get` and a `note.get` (D4).
Both keys are absent without the flag, for a server-search hit the store does not hold, and when the notes file cannot be read, which is logged and does not fail the read of the message: a client that finds no `note` key asks `note.get`, which is also what it does against a daemon older than the flag, since `message.get` ignores a key it does not know.

`message.search` takes `{"account": str, "query": str}` plus `mailbox`, `limit`, `order`, `body`, and the field filters `from`, `to`, `cc`, `subject`, `body_query`, `filename`, `has_attachment`, `after`, `before`, and returns:

```json
{
  "account": "work",
  "query": "ledger",
  "order": "newest",
  "hits": [{
    "uid": 3,
    "mailbox": "inbox",
    "message_id": "<markup@example.com>",
    "from": "designer@example.com",
    "subject": "Ledger in HTML",
    "date_sort": "2026-06-30T06:15:00",
    "date_display": "Tue, 30 Jun 2026 08:15:00 +0200",
    "flags": {"seen": true, "answered": false, "forwarded": false},
    "has_attachments": false
  }]
}
```

The params mirror `mp mail search --local`'s flags and the daemon builds the query with `search::from_cli`, so one parser serves every backend and the client sends what the user typed.
`body_query` is the wire name of the `--body` flag, because `body` is already the "send me the bodies" switch (`--full`) and one key may not mean two things; `body` defaults to `false` here and to `true` in `message.get`, deliberately, since `mp mail show` always prints a body and `mp mail search` prints one only under `--full`.
Hits come back in `order` (PERSO-273), `mp_protocol::listing::SearchOrder`: `newest` (the default, absent or `null`) and `oldest` by `date_sort`, a row whose `Date:` did not parse last in both, or `relevance`, the bm25 rank and then newest first; the answer echoes the order it applied, and an unknown one is `-32602`.
The order is the SQL's, so `limit` keeps the first rows of it, and each hit is a `message.list` row, `selector` included, plus the `mailbox` it was found in.
`mailbox` is resolved as `message.list` resolves it and falls back to the query's own `in:` directive; an unknown one is `-32602`.
An absent `limit` means every hit.
A query the search layer cannot use, a lone quote or bare punctuation, is `-32602` and not `-32603`: the parameter is wrong, not the store.
A query nothing matches is an empty `hits` array, not an error.
A term of a single word of three characters or more matches any part of a word in the subject, the sender or the body, whatever the case (`sanierung` and `DACH` both find "Dachsanierung"), a shorter one matches the beginning of a word, and a quoted phrase of several words matches those whole words in order (PERSO-276).
A store an older build wrote fills its substring index in the background after the daemon starts, and until it is complete the same query matches whole words only; the answer does not say which, since nothing about the call changes.

`message.thread` takes `{"account": str, "row_id": i64}`, `{"account": str, "id": str}` or `{"account": str, "selector": str, "mailbox": str|null}` and returns the conversation the addressed message belongs to (`LST-10`):

```json
{
  "account": "work",
  "thread_id": "<Bericht@example.com>",
  "subject": "Re: Bericht",
  "messages": [{
    "id": 3141,
    "mailbox": "inbox",
    "message_id": "<Bericht@example.com>",
    "from": "Ivana <ivana@example.com>",
    "own": false,
    "date_display": "Thu, 2 Jul 2026 13:57:30 +0200",
    "flags": {"seen": true, "answered": true, "forwarded": false, "flagged": false},
    "has_attachments": false,
    "current": false,
    "selector": "mp://work/inbox/Bericht@example.com"
  }]
}
```

The rows are `mp_protocol::listing::ThreadMessage` and the answer is `ThreadListing`.
The grouping is `store::read::thread_messages`: the set of rows ingest gave the same `thread_id`, which is the `Message-ID` of the root the `In-Reply-To` / `References` chain resolved to, decided once at ingest and read out of the indexed column rather than recomputed from headers.
A message ingest assigned no thread to is its own thread, so `thread_id` is then its own `Message-ID`.

The order is `date_sort ASC, id ASC`, the reverse of a listing: a conversation reads oldest to newest, the way the `T` overlay threads one; the conversation list's expansion shows it newest first in both clients, by reversing this order.
One row per `Message-ID`, because the same message sits in the Inbox and in the Archive after a move and the conversation is a list of messages rather than of copies; the row that survives is the first one the order yields, which is the earliest copy ingest saw.

**A thread row is not a listing row.** It carries `mailbox`, which a listing names once for every row it holds, because a conversation crosses mailboxes and a client opens a row in the one it is in; it carries no `date_sort`, no `uid` and no `to`/`cc`/`bcc`, because the daemon orders the conversation and the overlay renders a sender, a date, four flag markers and a mailbox.
It does carry `selector`, the canonical `mp://` name a listing row gives the same copy (`mp://<account>/drafts/<id>` for a draft member), which is what `y` copies on an expanded member, and a draft member carries its file as `path` (#0142).
A client that wants the whole message asks `message.get` with the row's `id`, which is the same `messages.id` a listing row carries under the same name.

`current` marks the message the conversation was opened from, and it is decided on the `Message-ID` rather than on the row id: the dedup above may have kept another copy of the addressed message, so the marked row can carry an `id` other than the one the call named.
`own` says the member is the user's own message (PERSO-179): its `From:` address is the account's `default_from` address, compared case-insensitively on the address alone, or it sits in the `sent` mailbox.
The address makes a note to self listed in the Inbox `own` as much as its Sent copy, and the mailbox makes a Sent copy `own` when it went out from an alias or a former `default_from`, which the configuration does not name; the daemon decides it because it is the side that holds the configuration.
`subject` is the addressed message's `Subject:` verbatim, `""` when it carried none, and the client renders its own `(no subject)` placeholder.
`note` is the state of the note on a member, a message by its `Message-ID` and a draft member by its id, absent when it has none (PERSO-315).
`has_attachments` is the member's own attachment mark, the one a listing row carries for the same copy, so an expanded conversation draws the clip on the message that holds the file; it is `false` for a draft member and from a daemon older than the field.

**A message with no relatives answers with itself alone.** A one-row conversation is the truthful answer to "what else is in this thread", and the client is what turns it into a sentence: the TUI says "No related emails for this message in the store" and opens no overlay for it.
An empty `messages` array would be a different claim, that the store holds not even the message that was addressed, which is `-32602` instead.

The address, the `mailbox` narrowing and their refusals are `message.get`'s but for a drafts selector: naming none or more than one of the three is `-32602`, a `row_id` no message has is `-32602`, an unknown account is `-32005` and an account with no store is `-32006`.
A drafts selector is `-32602` in the selector's own words, without the hint `message.get` adds, since reading the draft is not its conversation.
As in `message.get`, it is refused after the account check and before the store check, so an account with no store answers it with the same `-32602` rather than the `-32006` above.

Two optional parameters make the answer the expansion of a conversation row ([The conversation listing](#the-conversation-listing)); without them the answer is the one above, byte for byte.

- `prefer_mailbox: str` changes which copy of a `Message-ID` the dedup keeps: the copy in this mailbox when there is one, and otherwise the first row as above. It resolves as `message.list`'s `mailbox` does, so an unknown mailbox and Drafts are `-32602`. An expanded inbox conversation then names the inbox copy, the row an action on the collapsed row would have touched.
- `include_drafts: bool`, `false` by default, adds the drafts that answer or forward a member of the conversation, by `Message-ID`, as members among the messages ordered by their file's `mtime` against the messages' `date_sort`. A draft with `status: sent` is left out, since the Sent copy stands for it.

A draft member is a `ThreadMessage` with `draft_id` set to its draft id, `id: 0`, `mailbox: "drafts"`, an empty `message_id`, the account's `default_from` as `from`, `own: true`, the frontmatter `date` (or `""`) as `date_display`, no flag set, `has_attachments: false` and `current: false`.
A message member carries no `draft_id` key, which is what keeps an answer without drafts unchanged.
The drafts are read from the `drafts` table of the account's store, the index `has_draft` reads too, rather than from a scan of the drafts directory.
The rows of the account's `drafts` mailbox, the server copy of a draft once #0143 syncs it, are left out of every conversation, so a draft is never listed twice.

### Message mutations

Five methods change a received message, and each of them owes the server an operation.

| method | kind | params | result |
|---|---|---|---|
| `message.archive` | command | `{account, row_id\|id\|selector, mailbox?, settle?}` | `{account, id, selector, mailbox, moved_to: {mailbox, selector}}` |
| `message.delete` | command | `{account, row_id\|id\|selector, mailbox?, settle?}` | `{account, id, selector, mailbox}` |
| `message.move` | command | `{account, row_id\|id\|selector, mailbox?, destination, settle?}` | `{account, id, selector, mailbox, moved_to: {mailbox, selector}}` |
| `message.set_flag` | command | `{account, row_id\|id\|selector, mailbox?, flagged, settle?}` | `{account, id, selector, mailbox, flagged}` |
| `message.set_read` | command | `{account, row_id\|id\|selector, mailbox?, read, settle?}` | `{account, id, selector, mailbox, read}` |

Five methods rather than flavours of one: archiving and moving move a row and owe a `Move`, deleting drops a row and owes a `Delete`, and the two flag setters rewrite one axis each and owe a `SetRead` or a `SetFlagged`.
Only the movers have anything to roll back when the server refuses.
All five are commands, because each moves the daemon's revision and invalidates `message:<account>/<mailbox>/<uid>`, and all five are `durable`: a caller that asked to settle may not have the drain torn down because its socket went away.

`destination` is the mailbox a move lands in, resolved by role, slug or sidebar label exactly as `message.list`'s `mailbox` is, and Drafts is not one of them.
A destination that resolves to the mailbox the message already sits in is `-32602` (`<selector> is already in <mailbox>`), refused before the backend is resolved: the server would be owed a move onto itself (PERSO-235).
It is not spelled `mailbox` because that key already narrows a selector address on the same method, and one key may not mean two things.
`flagged` and `read` are the *new* state and are required booleans: the daemon does not toggle, because a toggle over a row a client has not re-read is a race with the last sync.

**`settle` decides whether the answer is the settled outcome or the queued one**, and it defaults to `true`.
With `settle: true` the order of the four steps is the pre-daemon command's, and it is the whole safety property of the slice: resolve the account, resolve the message, **resolve the backend**, and only then commit the row change and drain the op it owes.
A settled `message.delete` of a message its server folder no longer holds at all, because another client moved or deleted it since the last sync, succeeds and the row stays deleted; a settled `message.archive` or `message.move` of one fails with `-32603` `Email with Message-ID <id> is no longer in <folder> on server: already moved or deleted elsewhere; the next sync will show where` and the row returns to its mailbox (PERSO-245).
A folder that still holds copies the op cannot take for the row's is not that case, and the delete fails as before.
When a refused settled move also undid later ops on the message, its error ends with `; also undid <n> later change(s) on this message, which did not run: op <id> (<kind>), ...` (PERSO-243).
An account with no credentials therefore refuses with the secret store's own sentence (`-32603` with `{account}`) and leaves the row exactly where it was, which is what preserves the blocking UX `mp mail archive` and `mp mail delete` have always had.
With `settle: false` the daemon commits the row change and the owed server op in one transaction and answers (#0039), and resolves no credential at all: an interactive client has never waited for a server on a keystroke, and one that had to resolve credentials could not mutate an account whose password is not in the keyring yet.
The answer does not wait for the op, but the daemon does not leave it for a tick either: the account's runtime drains the outbox and the mutation queue once the account's `settle: false` calls have been quiet for 1.5 s, one drain for a whole burst, and a tick that comes first drains it instead (#0133).
An op that drain rolls back is announced as `mutations.rolled_back`, below.

**A message is addressed exactly as `message.get` addresses one**: `row_id` is the `id` a `message.list` row carries, `id` is `"<mailbox>/<uid>"`, `selector` is the grammar the user types, `mailbox` narrows a selector the way `--mailbox` does, and none or more than one is `-32602`.
The refusals are that resolution's own sentences, ambiguity included, so a routed command reports what the pre-daemon one reported.

**The backend is resolved before the store is touched.**
An account whose credentials cannot be loaded refuses with the secret store's own sentence and leaves the row exactly where it was, rather than archiving it locally and queueing a move behind a password nobody has entered.
That refusal is `-32603` with `{account}`: the account is configured and its store is readable, so `-32005` and `-32006` would contradict what `account.list` says about the same account, and the caller's parameters were right, so it is not `-32602`.
Protocol 1 has no credentials code, and adding one would take a changelog entry without moving a user-visible byte.
The daemon opens the secrets backend at startup once a configuration loaded; a daemon that started with none opens it on first use, as `config.set_password` does.

`moved_to.selector` names the Message-ID as the store holds it, which is the "now" line `mp mail archive` and `mp mail move` print.

### The attachment listing

| method | kind | params | result |
|---|---|---|---|
| `message.attachments` | query | `{account, row_id\|id\|selector, mailbox?}` or `{account, hit: {message_id, mailbox}}` | `{account, selector, attachments: [{part, name, size, inline}]}` |

`message.attachments` lists the parts of one received message, each with the `part` `message.materialise_attachment` takes (PERSO-222).
It is how a client learns what to materialise: it lists the parts, shows them, and materialises the ones the user picked by the `part` each entry carries.
The types are `mp_protocol::attachment::{MessageAttachments, MessageAttachment}`, and the fixtures `message.attachments.{request,response}.json`.

**The list is in reading order**: the real attachments, then the images the HTML body shows by `cid:` URL (`inline: true`, PERSO-165), each group in the message's stored order.
That is the order `mp mail show`, the TUI picker and the desktop list show, so a client renders the answer as it comes rather than sorting it again.
`part` is the index in stored order, which is why it travels on every entry instead of being the entry's position: an inline logo stored first is the last entry and still `part: 0`.
`size` is the part's length in bytes, which is the `bytes` its handle reports, and `name` the file name the sender gave it, sanitised only when the handle turns it into a path.

The address is `message.get`'s, with the same refusals: exactly one of `row_id`, `id` and `selector`, `mailbox` narrowing a selector, or a server-search hit's `hit: {message_id, mailbox}`.
`selector` is the canonical selector `message.get` answers for the same message, so a CLI that resolved a typed selector phrases its next calls and its messages in it.
A hit the store holds is that row's listing; any other is read from the server's copy through the recent copies `message.get` shares, its `selector` the one a fetch would land it under, and a failure there is `-32603` with `{account}`.
A message with no attachment is an empty list rather than a refusal, because saying "no attachments" is the client's.

A *query*: it writes nothing, mints no handle and moves no revision, and it is `durable`, as every read is.
It is a method of its own rather than a reason to keep reading `message.get`'s `attachments`, which are part of the record `mp mail show` prints and stay there in stored order, for a reader displaying the message.

### Materialised handles

A client cannot read an account's blob store, so the daemon writes the bytes it asks for into its own runtime directory and hands back a path with an explicit lifetime.

| method | kind | params | result |
|---|---|---|---|
| `message.materialise_attachment` | client_integration | `{account, row_id\|id\|selector, mailbox?, part}` or `{account, hit: {message_id, mailbox}, part}` | `{handle, path, name, bytes, expires_at}` |
| `message.materialise_html` | client_integration | `{account, row_id\|id\|selector, mailbox?}` | `{handle, path, name, bytes, expires_at}` |
| `message.materialise_markdown` | client_integration | `{account, row_id\|id\|selector, mailbox?}` or `{account, hit: {message_id, mailbox}}` | `{handle, path, name, bytes, expires_at}` |
| `message.materialise_eml` | client_integration | `{account, row_id\|id\|selector, mailbox?}` or `{account, hit: {message_id, mailbox}}` | `{handle, path, name, bytes, expires_at}` |
| `message.release_handle` | query | `{handle}` | `{}` |

Like the read-only methods, all four open the store by path and take no engine lock: materialising is a read plus a write into the daemon's own directory, and neither makes the daemon an account's engine.
The two materialisers are *client_integration* because the daemon prepares the file and only the client's own process can open it; the release is a *query* because it moves no revision and invalidates no resource, handles being per-client scratch that appears in no snapshot and in no event.

**A message is addressed as `"<mailbox>/<uid>"`**, the last two thirds of the `message:work/inbox/41` resource, which a client composes from the mailbox it listed and the `uid` of the row it is holding.
The mailbox is taken literally rather than resolved through the account's configured roles, so a message in a mailbox the configuration no longer lists is still materialisable: a handle is about bytes in the store, not about what the sidebar shows.
The store's row id was the other candidate and is a rebuild away from meaning a different message; the `Message-ID` header was the third and is shared by the Inbox and the Sent copy of one message.

**`{selector, mailbox?}` addresses one too**, added in P4-U8 beside the `{id}` form and resolved exactly as `message.get` resolves it.
A client holding a selector cannot build `"<mailbox>/<uid>"` out of a `message.get` record, which carries the mailbox and the `Message-ID` rather than the uid, and re-listing the mailbox to find that uid would be a second query to answer a question the daemon already answers.

**`name` is the sanitised file name**, so a client builds its own destination without parsing the daemon's path.
The daemon never renames a part: two parts sent under one name come back as two handles carrying that one name, in two directories, and the `_1` rule that turns them into two files belongs where the names become paths, which is the client (`mp attachment save` applies it within one call, so saving the same message twice writes the same two names rather than growing a copy per run).
There is no `mime` on the wire: the store keeps no content type for a part, and deriving one from the extension is a guess a client can make for itself.

**`part` is a dense zero-based index into the message's user-facing attachment list in stored order**, with the iMIP sidecar excluded, and `message.attachments` hands it out on every entry ([above](#the-attachment-listing)).
Addressing by the store's raw `ordinal` would leak the hidden sidecar's position into a list it is deliberately absent from.

**`message.materialise_html` writes the browser rendition, not the raw markup**: the charset and the `Content-Security-Policy` meta tag the TUI's `b` binding injects before it hands a `file://` URL to a browser (#0037), with `cid:` references inlined as `data:` URIs.
A sender who wrote no markup is `-32602`, not a daemon failure.

**`message.html` answers the same rendition inline** ([below](#inline-html-rendition)), built by the same function, so the string it returns and the file this method writes are one byte sequence.
A client that hands a `file://` URL to a browser or another process wants the file; a client that renders into its own webview wants the string and has no handle to release.
The inline answer is capped at 8 MiB, and a rendition over it is refused with a `fallback` naming this method, which serves it at any size.

**`message.materialise_markdown` writes the store's own view of a message**, which is `store::read::render_markdown`: YAML frontmatter built from the `messages` row, then the stored plain text, which is either the sender's `text/plain` or the `html_to_plain` of their markup (#0075, `RD-06`).
It is the third member of this family rather than a method of its own, because the store keeps no Markdown file per message: the file era's `.md` files died with #0037, and what replaced them is a rendition built on every open, which is exactly what a handle is for.
It is not `message.materialise_html`, which renders the sender's markup for a browser where this renders the store's own view for an editor.

The file is written **mode 0444**, so `$EDITOR` opens the buffer read-only and says so instead of letting someone believe an edit reaches the message.
That is #0075's rule, and it moves to the daemon with the bytes.
`name` is the message's subject slugified, or `message-<row_id>.md` for a message with no subject, so a user reading three open buffers can tell them apart.
The rendition pins the row's body blob for the life of the handle, exactly as the html rendition pins the `html` blob (`ANO-6`).

**`message.materialise_eml` writes the message's raw RFC 822 bytes**, the file `mp mail export` copies out and a forward attaches (PERSO-174).
The bytes are the row's stored `raw` blob when it has one, which every IMAP ingest writes and the retention sweep never evicts, and the handle pins it.
A row without one (every Graph row) is answered from the server: Graph's `/me/messages/{id}/$value` export, the id found by the row's `Message-ID`, or an IMAP `BODY.PEEK[]` by `Message-ID` in the row's mailbox; nothing is written back to the store.
That server leg is why it is a method of its own in the code (`methods::message_eml`) and the one materialiser with an await in it; a failure there is `-32603` with `{account}`, as the other server legs answer.
`name` is `<YYYY-MM-DD>_<subject>.eml`, the day taken from the `Date:` header and dropped when it does not parse, the subject kept readable with the characters a file system refuses removed, and `message.eml` for a message with no subject.
It also takes a server-search hit with no row, `hit: {message_id, mailbox}`, the address `message.fetch` takes and instead of `row_id`, `id` or `selector`: a hit the store has since caught up with is that row's export, and any other is the server leg above, named off the bytes' own `Subject:` and `Date:`; nothing is ingested, so the hit stays a hit.

All four address a message as `message.get` does: exactly one of `row_id`, `id` and `selector`, with `mailbox` narrowing a selector.
`message.materialise_attachment` and `message.materialise_markdown` take `message.get`'s `hit` address too (PERSO-155): a held hit is its row's file, and any other is cut from the server's copy, a part by the `part` `message.attachments` lists for that hit and the view rendered as a stored row's is, read-only, named `message.md` when the subject slugs to nothing; nothing is pinned, since no blob was read.
`row_id` is documented here because this is the method whose call site holds one, and the other two accept it because the whole family resolves an address through one helper; widening them was additive and free (P5-U10c).
The TUI holds a `MessageRef`, which is the synthetic row key and nothing else (#0050), and making it spell `"<mailbox>/<uid>"` would make it carry a second identity for every listed row.
A message with no stored body renders with an empty body rather than refusing, because `render_markdown` degrades the way `mp mail show` does.

**The file lands at `<data_dir>/runtime/handles/<handle>/<name>`**, one directory per handle at mode 0700, where `<name>` is the sanitised attachment filename or `message.html`.
One directory per handle is what lets the file keep the sender's own name (`vertrag.pdf`, not a hash) without two handles colliding, and what makes a release a directory removal derivable from the id alone.
The name is sanitised with the rule `mp attachment save` applies, so a hostile `Content-Disposition` cannot escape the directory.
`bytes` is the length of the file at `path` and not the size of the backing blob: for an attachment the two agree, for a rendition they do not, because the CSP tag is added after the blob is read.
`handle` is opaque, non-empty and drawn from `[A-Za-z0-9_-]`, because it is also a directory name; a client echoes it and never parses it.

**Expiry, not disconnection, ends a handle.**
All three methods are `durable`: a GUI that opened an attachment in a viewer and then lost its connection must not have the file pulled out from under it.
`expires_at` is RFC 3339, one lifetime ahead of the call, and a handle is live strictly before that instant.
The lifetime is ten minutes, overridable through `MAILYPOPPINS_DAEMON_HANDLE_TTL_MS` ([daemon-operations.md](daemon-operations.md#materialised-handles)).
Expired handles are reaped lazily, at the top of every handle call: the entry goes and its directory is unlinked.
A client that needs its file longer materialises it again rather than betting on a comparison.

**A live handle pins every blob its materialisation read**, and the retention sweep skips a pinned blob (`ANO-6`), so a sweep running beside a viewer cannot evict the file it has open.
An attachment pins one blob; a rendition pins the `html` blob, plus the `raw` blob when the markup carried `cid:` references and the inline-image scan had to parse it.
The pin ends with the release or with the expiry, and the next sweep reclaims.
It holds back candidates and nothing else: the store's size, the warn-then-evict marker and the half-store guard are unchanged, and `--force` overrules that guard and never a pin.

An unknown account is `-32005` with `{account}` and a configured account with no readable store is `-32006`, the two refusals every read method makes.
Everything else a caller can get wrong is `-32602`: an id that is not `"<mailbox>/<uid>"`, a message the account does not hold, a `part` that is not one of the message's attachments or is absent, a message with no markup, and an unknown, already released or expired handle.
Those last three are one answer on purpose: all of them mean "you are not holding that", and which of the three it was is not a distinction a client can act on.

### Inline HTML rendition

| method | kind | params | result |
|---|---|---|---|
| `message.html` | query | `{account, row_id\|id\|selector, mailbox?, text_fallback?, body_limit?}` | `{account, row_id, html, bytes, remote_images, text?}` |

`html` is the browser rendition `message.materialise_html` writes to its file, byte for byte: the sender's markup with its charset forced to UTF-8, the `Content-Security-Policy` meta tag prepended, `<meta http-equiv="refresh">` stripped, and every `cid:` image the raw message resolves inlined as a `data:` URI.
The tag's policy is `mp_core::parse::csp_policy`'s: `default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'`, and with `[reader] remote_images = true` in the configuration the same text with `img-src data: https:` (PERSO-352), so `https:` images load and `http:` ones stay blocked.
The daemon reads the key from its live configuration at each call, for `message.html`, `message.materialise_html` and `draft.html` alike, so a `config.reload` reaches the next rendition, and `config.get` serves it as `config.reader.remote_images`, the value those renditions follow, for a client that writes or serves a rendition of its own (PERSO-386).
`message.html` and `draft.html` carry `remote_images`, the policy that rendition was written under, read from the same configuration snapshot as its tag: a client that serves the rendition under a header of its own takes the header's policy from this member, so a reload between two calls cannot make the header and the tag disagree.
`message.materialise_html` answers the five keys every materialisation answers and no policy: a browser opens its file under the file's own tag, and a client that serves the file under a header of its own serves it strictly.
A daemon older than the member answers without it, and a client reads that as `false`: a newer desktop app against an older daemon blocks remote images whatever the configuration says, and the policy reaches the reader again once the daemon is upgraded.
A reload the daemon refuses keeps its previous configuration, this key with it, until the file loads again.
A client that shows `html` under a policy of its own, a response header for one, has to allow what the tag allows, since a browser enforces both.
The TUI writes a draft's `html` to its file as it came, so the daemon's reading decides; markup no daemon rendition exists for, a server-only search hit's, a client hardens itself with `inject_csp_meta` under the key `config.get` serves at that call, strict when the daemon does not answer (PERSO-407).
The desktop app serves its reader frame, and writes the draft it opens in the browser, under the `remote_images` of the answer it renders, and asks `config.get` for the key only for a search hit it opens in the browser, so the reader and `tb` follow one setting and an edit reaches both at the next `config.reload`; a stored message it opens in the browser is the file `message.materialise_html` wrote, so the daemon's reading decides there.
No client decides from a copy of the configuration it kept.
The refresh stripping is a defence in depth, not a guarantee: CSP has no directive that governs navigation, so a client that displays `html` must still refuse any top-level navigation away from it itself.
The daemon builds both answers with one function, and `tests/daemon_html_inline.rs` compares them on a message with a `cid:` image.
`bytes` is the UTF-8 length of `html`, which is the `bytes` the file path reports for the same row; `row_id` is the row the address resolved to, so a caller that sent a selector learns which row it rendered.

A separate method rather than `message.get { html: true }`, because `message.get` answers the `mp mail show --json` record and its `body` is the stored plain text a terminal prints; the rendition is another artefact of the message, with its own refusal (no markup is `-32602`) and its own size limit, and folding both into one record would give `message.get` two refusals for one flag.
A *query* rather than *client_integration*, because nothing is written, no handle is minted and nothing outlives the call; it is `durable`, like every read, and the blobs it reads are not pinned, since the retention sweep has nothing to pull out from under once the answer is sent.
The types are `mp_protocol::rendition::{MessageHtmlParams, MessageHtml, InlineHtmlRefusal}`, and `mp_client::queries::message_html` is the typed read.

**A rendition over 8 MiB (`mp_protocol::rendition::MAX_INLINE_HTML_BYTES`) is `frame_too_large` (`-32004`)** with `data` `{limit, seen, fallback: "message.materialise_html"}`: the answer would not fit the frame a client should be made to hold, and `fallback` is what tells this refusal apart from one the transport made.
The limit is half the 16 MiB response cap, which leaves the JSON escaping of the string room inside one frame; a pathological rendition whose escaping still breaches the cap is the transport's own `frame_too_large`, without `fallback`, and the same fallback applies.
The address refusals are `message.get`'s, and the account refusals are `-32005` and `-32006`, as for every read.

`text_fallback` (optional, default `false`) turns the no-markup refusal into an answer: a message with no markup answers `html: ""`, `bytes: 0` and `text`, the body keys of `message.get`'s answer for the row (`body`, and `body_truncated`, `body_pending` or `body_unavailable` when they apply), read under the request's `body_limit`, which means what it means for `message.get` and is ignored without `text_fallback`.
It exists so a reader opening a plain message sends one request where it sent a refused `message.html` and a `message.get` (D4).
`text` is absent from every rendition and from every answer to a request without the flag; a daemon older than the flag ignores it and refuses with `-32602` as before, which a client handles as it always did, by asking `message.get`.
The type is `mp_protocol::rendition::MessageHtmlText`.

### The `config.*` family

The daemon owns the configuration: it is the only component that parses a complete `config.toml`, and `config.*` is how a client reads it, checks an edit, swaps it, adds an account, stores a password, logs in, resets the secrets and migrates a file-era account.
Ten methods, all of them `durable`, because a configuration swap undone by a disconnect would leave the daemon serving a configuration nobody chose.

| method | kind | params | result |
|---|---|---|---|
| `config.add_account` | command | `{account: {…}}` | `{added, updated, removed}` |
| `config.cutover` | operation | `{account, dry_run}` | `{account, dry_run, drafts: {imported: [path], already_indexed, skipped: [line], collisions: [line]}, remnants: [{path, md_files, bytes}]}` |
| `config.get` | query | `{}` | `{revision, path, state, config}` |
| `config.init` | command | `{account: {…}, replace?, secrets_backend?, theme?, notifications?}` | `{added, updated, removed, path}` |
| `config.oauth2_login` | operation | `{account, candidate?: {…}}` | `{stored, account, kind, key}` |
| `config.probe` | query | `{account: {…}, check, password?}` | `{ok: true, mailboxes?}` or `{ok: false, error}` |
| `config.reload` | command | `{}` | `{added, updated, removed}` |
| `config.reset_secrets` | command | `{}` | `{removed: [path]}` |
| `config.set_password` | command | `{account, kind?, value}` | `{stored, account, kinds, keys, kind?, key?}` |
| `config.validate` | query | `{toml}` | `{ok}` or `{ok: false, errors: [{line, message}]}` |

`config.oauth2_login` is the one method whose progress a user has to read: it publishes one `operation.progress` with `phase: "device_code"` and `message: "<url> <code>"`, which is the verification URL and the code, and the client renders the block from it. Nothing else about the login travels, the access token least of all.

`config.cutover`'s `skipped` and `collisions` are rendered lines rather than structured rows, because both are `Display` types the CLI prints verbatim and a client that re-worded them would be inventing a second spelling of one fact.

`config.reset_secrets` removes the encrypted secrets file first and then every OAuth2 token cache in path order, which is the order it lists them in `removed`.
With the encrypted-file backend, a daemon that holds a refused login then writes a new secrets file with the one entry `login-gate-key`, the key `login-holds.json` is hashed under, so the refusal stays kept (PERSO-309, [secrets.md](secrets.md)): while the refusal is held the file is back after every reset, one that failed after removing it included, and each following reset removes it and lists it again.
With `secrets_backend = "keyring"` the reset leaves the key in the keyring, and the daemon writes nothing.
A call refused for its parameters (`-32602`) removes nothing, writes nothing and opens no secrets backend.
A reset that ran opens the secrets backend only in a daemon whose configuration loaded (one that started over a secrets file it could not decrypt opens it here), so a daemon with no configuration, or one that does not load, takes the backend its first configuration names.

**The configuration revision.** `config.get` wraps the configuration rather than being it, because a client that reads one needs to know *which* one it read.
`revision` starts at 0 for whatever the daemon loaded at startup, including "no configuration at all", and moves by one per successful swap; it is the same counter `config.changed` carries as `config_revision`, and it is not the state revision, which moves on every event from every source.
A rejected candidate moves it not at all, because nothing was swapped, which is why `config.invalid` carries no revision.
`path` and `state` are the two facts `initialize`'s `config_status` reports, spelled the same way (`ok`, `absent`, `invalid`), recomputed from the live snapshot so a client that connected before a `config.init` does not have to reconnect to learn the file now exists.

**Effective means after serde defaults, not after the engine's clamps.**
A `config.toml` that omits `smtp.port` reports `465`, because that is what `GlobalConfig` holds once it has loaded.
The `[1, 8]` and `[0, 600]` clamps on `imap.fetch_concurrency` and `imap.body_fetch_deadline_secs` belong to `ImapConfig::load`, which needs credentials and is not on this path, so `config.get` reports the loaded value.
Retention is reported resolved, per-account overrides layered over the global table with every optional filled in, which is what the engine acts on.

**Secrets never travel.** `smtp.password` and `imap.password` are always present and always the literal `<redacted>`.
Present, because their absence would say "no password is stored", which is a fact about the secrets backend and one a redacted read must not go and look up; the literal, because a length, a prefix or a fixed number of asterisks all leak something.
Whether a password is stored is `account.credentials`'s answer ([Read-only methods](#read-only-methods)), asked for by the screen that shows it.
`oauth2.client_id` is not redacted: it is a public identifier, `mp config show` prints it in the clear, and redacting it would break the one screen that exists to diagnose an OAuth2 setup.
An account's `calendar_backend` is reported as the file writes it, `null` when the auth method decides it, `ews` is its `[accounts.ews]` table (`endpoint`, `username`, `password_from`, `delegate_calendars`), `null` when there is none, and `caldav` its `[accounts.caldav]` table (`url`, `username`, `password_from`), `null` when there is none; `password_from` names which stored password the login uses by its kind, `imap` or `smtp`, and nothing is read from the secrets for it.

**`config.validate` is a pure function of the string it is given.**
It reads no file, writes no file, swaps nothing and moves no revision: it is the "would this load?" a GUI asks while the user is still typing, running the same three checks the loader runs (legacy keys, the TOML parse, retention) against the parameter.
A `line` is the 1-based line of the offending token, and `null` when the diagnostic has no position: a TOML syntax error carries a span, a semantic refusal does not, and inventing a position would send a user to an innocent line.

**A swap is stop-removed, then update, then start-added, and the announcement comes last.**
A removed account publishes `state.remove` of `account:<name>`; an updated or added one publishes `account.state_changed` when its runtime settles; `config.changed` is published after every per-account event of that swap, so everything the reload did is in front of the event that announces it.
The order matters beyond tidiness: releasing a removed account's engine lock before an added account tries to take one is what lets an account be renamed in one edit without the new runtime losing a race to the old one.
`config.reload` answers only once every runtime it touched has settled, so "the lock is free again" is not something a caller has to poll for.
An account counts as *updated* when the object `config.get` reports for it changed, or one of the keys its runtime reads that the object leaves out: `mailboxes.drafts`, `mailboxes.trash`, `mailboxes.junk`, the `[[accounts.mailboxes.override]]` entries and `drafts.mirror` (PERSO-320); the three lists are sorted lexicographically, so two daemons reconciling the same edit report it identically.
Every successful swap publishes exactly one `config.changed`, even when all three lists are empty.

**A rejected candidate changes nothing.**
`config.reload` on a file that does not load answers `-32007` with `{path, line?, message}` and publishes a `config.invalid` event carrying the same three fields, so a caller and a watcher render one diagnostic.
The previous snapshot stays live, its runtimes keep serving and keep their engine locks, and the revision does not move.

**`config.init` and `config.add_account` carry no secret and validate before they write.**
The candidate document is built in memory, validated, and only then written, so a refusal leaves `config.toml` byte-identical.
`config.init` refuses an existing file with `-32602` naming it unless `replace` is `true`, because `mp config init` asks "Overwrite? [y/N]" in the client and a daemon has nobody to ask; `config.add_account` refuses a missing file with `-32602` naming `config.init`, and a duplicate account name with `-32602` naming the name.
The daemon-era equivalent of the wizard's password prompt is a second call to `config.set_password`: one path into the secrets backend is one path to audit.
The account's `mailboxes` object takes `inbox`, `archive` and `sent`, then `drafts`, `trash` and `junk` for a role folder the server does not mark, each a server name or `{server}`, and `overrides`, a list of `{match, policy}` written as `[[accounts.mailboxes.override]]` in order (#0141); a policy other than `sync`, `status-only` or `ignore` is `-32602`.
`extra` is still read, for a hand-written block, but neither wizard sends it: the daemon syncs every folder the server lists.

**The setup wizards run on these methods.** `mp config init`, `mp config add-account` and the desktop account wizard prompt in the client and do everything else here: `config.probe` tests a login or lists the server's mailboxes for the account being described, `config.oauth2_login` with a `candidate` signs it in, `config.init` or `config.add_account` writes it, and `config.set_password` stores each password the user typed, once the account exists.
Nothing is written until the last prompt is answered, so an abandoned wizard leaves `config.toml` and the secrets backend as they were.

**`config.probe` dials an account the configuration does not hold yet.** `account` is the block `config.init` and `config.add_account` take, read through the same loader, so a probe and the write that follows agree about every default; `check` is `smtp` (log in and hang up, sending nothing), `imap` (log in and out), `graph` (acquire the Graph client) or `mailboxes` (the server's mailbox names, or a Graph account's folder names, in the server's order).
A password account sends `password` for `smtp`, `imap` and `mailboxes`; a `graph` account is probed with the token its own `config.oauth2_login` with a `candidate` staged under `tokens/candidates/`, never with a configured account's.
A token candidate named like a configured account is `-32602` while it has no staged sign-in: it names its own servers, and the configured account's token must not reach them.
A server that refuses is an answer, `{ok: false, error}`, rather than a refusal of the call, because the wizard prints it and asks again; a check that cannot run (an unknown `check`, a password account with no password, SMTP on a Graph account) is `-32602`.
The password is used for the one session and dropped: never stored, logged or echoed, and the parameters' `Debug` prints `<redacted>` for it.
It is a query, as `mailbox.list_server` is: it writes nothing here or on the server.

**`config.oauth2_login` takes a `candidate`.** The block is read through the loader and used instead of the configured account of the same name, with the same refusals, so the wizard signs an account in before writing it.
A block naming the retired `auth_method = "oauth2"` is refused by every method that takes one (`config.probe`, `config.oauth2_login`, `config.init`, `config.add_account`) with `-32602` and the sentence that says how to switch.
The token is staged under `tokens/candidates/<account>.enc` rather than cached under `account`, and `config.init` or `config.add_account` moves it to `tokens/<account>.enc` when it writes a `graph` account of that name, after the file and before the account's runtime starts.
An abandoned wizard, or one whose candidate is named like a configured account, leaves that account's token untouched; `config.reset_secrets` removes staged sign-ins with the other caches.
Each candidate sign-in first drops the staged sign-ins written more than a day before, which only an abandoned wizard leaves: one younger may belong to a wizard still running in either client, and a wizard that comes back after a day signs in again.
The daemon drops them by the same rule as it starts, before it binds its socket, so the sign-in of a wizard never run again does not stay until `config.reset_secrets`.
A candidate named other than `account` is `-32602`.

**`config.set_password` publishes no event of its own.**
A stored password changes nothing a client can observe, because `config.get` said `<redacted>` before and says `<redacted>` after; its `affected` names `account:<name>` so a client holding a per-account view re-reads what depends on credentials.
It ends the hold of the account's refused logins on the daemon's list (PERSO-296), asks the account's runtime for a drain so what they held goes out now, and re-evaluates the health checks, which publishes the `diagnostic.check_changed` of an account check that recovers.
The key is the one the existing backend already uses, `smtp-password-<account>` or `imap-password-<account>`, so the daemon and the pre-daemon binary agree about where a password is.
Without `kind` (absent or `null`, PERSO-297) the one value is stored as both, the IMAP password first since the first stored starts a new account's first sync (PERSO-199), in one call, so no client exiting between two calls leaves one password new and the other old, and a failed SMTP write puts the IMAP password back (the one there before, or none), answering `-32603` "storing the imap and smtp password of <name>: <reason>; nothing was changed"; only when that put-back fails too is the IMAP password left new, which the `-32603` says ("the new IMAP password of <name> is stored and the SMTP one is not: ...; set the SMTP password with mp config set-password -A <name> smtp"), and the IMAP login's hold is let go; `kinds` and `keys` list what was written in that order, and `kind` and `key` are there too, as before, when one password was named.
A Graph account has no password: any `config.set_password` of it is `-32602` naming `mp config oauth2-login -A <name>`, with the account in `data`.
An unknown account is `-32005` with `{account}`, and neither its message nor its payload echoes the value: an error message is the single most likely place for a secret to escape.
The backend is opened on first use rather than at startup, because a first run has no configuration to select one from; a daemon that has already opened one keeps it, so changing `secrets_backend` takes a restart.

### The `draft.*` family

The daemon watches every account's drafts directory and the signatures directory, so a draft written by `$EDITOR`, by an agent or by the daemon itself reaches every client as an event without anybody asking.
The watcher is described in [daemon-operations.md](daemon-operations.md); what it produces on the wire is the three kinds below and the snapshot rows above.

The family is the seventeen methods below, all served from protocol 1 and all durable: a draft written half way because its caller hung up is what this family must never produce.

| method | kind | params | result |
|---|---|---|---|
| `draft.approve` | command | `{account, id}` | `{account, id, status: "approved", path}` |
| `draft.attach` | command | `{account, id\|selector, path}` | `DraftAttachments` |
| `draft.attachments` | query | `{account, id\|selector}` | `DraftAttachments` |
| `draft.create` | command | `{account, name, body?, headers?, no_signature?, signature?}` | `DraftCreated` |
| `draft.create_from_message` | command | `{account, kind, message, no_signature?, signature?}` | `DraftCreated` |
| `draft.demote` | command | `{account, id}` | `{account, id, status: "draft", path}` |
| `draft.detach` | command | `{account, id\|selector, index}` | `DraftAttachments` |
| `draft.discard` | command | `{account, id\|selector, force?}` or `{account, sent: true}` | `{account, id, selector, status}` or `{account, cleared, kept}` |
| `draft.forward` | command | `{account, source, as_attachment?, body?, headers?, no_signature?, signature?}` | `DraftCreated` |
| `draft.html` | query | `{account, id\|selector}` | `DraftHtml` |
| `draft.list` | query | `{account, status?}` | `DraftListing` |
| `draft.path` | query | `{account, id\|selector}` | `DraftLocation` |
| `draft.preview` | query | `{account, id\|selector, full?}` | `DraftPreview` |
| `draft.reply` | command | `{account, source, all?, body?, headers?, no_signature?, signature?}` | `DraftCreated` |
| `draft.resolve` | command | `{account, id\|selector, keep}` | `DraftResolved` |
| `draft.set_headers` | command | `{account, id\|selector, headers?, splice_signature?, no_signature?, signature?}` | `DraftLocation` |
| `draft.validate` | query | `{account, id?\|selector?}` | `DraftValidation` |

The result types are `mp_protocol::draft`, beside `mp_protocol::events`: they are wire shapes, so they live in the crate a client links rather than in the daemon crate a client must never link.
`DraftCreated` is `{account, id, selector, path, source, subject}`, whose `source` is `{id, selector}` for a reply or a forward and absent for a draft made from nothing, and whose `subject` is the one the file was written with, read back from it: the builder's `Re:` or `FW:`, a `headers` override, or `""` for a skeleton.
`DraftListing` is `{account, drafts, skipped, collisions}`, whose rows are `{id, selector, path, status, to, cc, bcc, subject, date, valid, ready, server?}` in the index's order, newest created first and ties by id, where the creation time is the `date:` field, else the file name's `YYYY-MM-DD-HHMM` prefix, else the mtime, so an edit or a status change never moves a draft; `to`, `cc`, `bcc`, `subject` and `date` stay nullable, which is where the row differs from the snapshot's, and `skipped` names a file that will not parse by path because such a file has no id to be named by (#0080).
`cc` and `date` are the index's own columns and joined the row in P5-U4, for a client that lists drafts beside received mail: such a list prints the Cc line and sorts a draft by its `date:` field, falling back to the `YYYY-MM-DD-…` stem of `path` when the file has none.
`mp draft list` reads neither.
`bcc` is the file's `bcc:` field and joined the row in #0131, for a recipients dialog that edits all three recipient fields from the row it lists.
`DraftValidation` is `{account, reports, skipped?}`, whose reports are `{id, selector, valid, error, warnings}` and whose `skipped` is `draft.list`'s, `[{path, error}]`: a validation of the whole account names each file that will not parse there, since such a file is an invalid draft with no id to report it under, and the CLI prints it as an invalid line and counts it in its exit code (PERSO-298).
`skipped` is absent when there is none, from a validation of one draft, and from an older daemon, so a client reads a missing member as empty.
`DraftLocation` is `{account, id, selector, path, status}` and `DraftPreview` is the dry run's record, whose body is cut at 500 characters while `body_truncated` is decided on 500 bytes, unless `full: true` asks for the whole body (the desktop's preview, PERSO-101), and whose `signature` is `null` for the CLI, because the body already carries it (#0099).

**A reply or a forward addresses its source three ways and may override its headers.**
`source` is `{id}`, `{row_id}` or `{selector, mailbox?}`, exactly one of the three: `id` is the store's `"<mailbox>/<uid>"` key, `row_id` is the `messages.id` a `message.list` row carries, and `selector` is the grammar `mp draft reply` takes from a user.
`row_id` joined them in P5-U6 for the reason P5-U4 added it to `message.get`: a client holding a listed row has that id and nothing else, and re-deriving a `"<mailbox>/<uid>"` for it would make it carry a second identity per row.

**`as_attachment: true` forwards the source as one `.eml` part** (`mp draft forward --as-attachment`, PERSO-174).
The bytes are `message.materialise_eml`'s, so a Graph row is fetched from the server first, and they are written to `<account>/attachments/<message-id>/<date>_<subject>.eml`, where a forward's carried parts already go; the draft lists that one file instead of the original's parts, which are inside it, and the `.eml` extension is what makes the send label the part `message/rfc822`.
The body is Outlook's, the signature alone, with no quote marker, header block or companion HTML (`mp_core::draft::ATTACHED_FORWARD_BODY`).
A source whose bytes cannot be had is `-32603` with `{account}` and writes no draft.
The source of a forward may also be a server-search hit with no row, `{hit: {message_id, mailbox}}`: with `as_attachment` the `.eml` is `message.materialise_eml`'s for that hit, and the forward's headers are parsed out of it by the same builder.
An inline forward of a hit (PERSO-155) is the held row's forward when the store has caught up with it, and otherwise is built from the server's copy, carrying its parts as a stored row's forward carries them (an inline image the HTML shows by `cid:` left out, a repeated name written as `name_1`), which `draft.create_from_message` cannot; `headers` applies to both, so a client's forward wizard asks for the recipients of a hit as it does for a stored row.
A reply to a hit goes through `draft.create_from_message`, and a hit source on `draft.reply` is `-32602`.

**`draft.create_from_message` is the one draft built from a message rather than from a row.**
A server-search hit that resolved to no local row has no `messages.id`, no uid and no selector, and its content is the fetch the client is already rendering; `draft.reply` and `draft.forward` cannot build that draft, because every form of their `source` is an address into the store.
So this method takes the message itself: `kind` is `"reply"`, `"reply_all"` or `"forward"`, and `message` is `mp_protocol::draft::DraftMessage` `{from, to, cc, reply_to?, subject, message_id, date_display, body_text, html_body}`, the subset of a `ServerSearchHit` the builder reads, under the hit's own field names.
A reply goes to `reply_to` when it is present and to `from` otherwise, as a reply to a stored message does.
When `from` is the account's own `default_from` address (a sent message), both builders address the original `to` instead, plus the original `cc` for a reply-all, with the account's own address dropped unless it is the only `to` (PERSO-99).
The result is `DraftCreated` with `source: null`: there is no stored message to name.

It is a method of its own rather than a fourth form of `source` because the two are different questions.
A `source` is an address, so every form of it needs the account's message store and takes the family's `-32006`; this one needs none, which is what lets it build a reply for an account whose store holds nothing and for a mailbox the sidebar does not list.
It also **ingests nothing**: the message stays unknown to the store, no row appears in a mailbox, and no unread count moves, which is the difference between quoting a message and downloading it.
The overlay has a separate key for downloading it, and that key is `message.fetch`.

`message_id` is nullable, so a hit a server returned no `Message-ID` for still gets a reply; the draft records `in_reply_to` only when there is one.
`message` carries no attachments and a forward built this way quotes the message and attaches nothing, where a forward from a stored row materialises the original parts into the account's stable attachment mirror (#0006).
That is not a choice this method makes: a client holding a server-only hit has no parts to send, because `message.search_server` streams the envelope and the two body renditions and not the blobs.

`no_signature` and `signature` are `draft.reply`'s, unchanged, and the `from` is the account's `default_from` exactly as it is there.
There is no `headers` override: the compose wizard writes its recipients over a draft built from a *row*, and no flow collects them for a server-only hit.

`headers` is `{to, cc, bcc, subject}`, all four required once it is present and an empty string clearing the field, and it rewrites the built draft's frontmatter in place.
`draft.create` takes the same `headers` and a `body`, the compose wizard's inline body (#0131): the trimmed text goes above the signature block with one blank line between, and an absent or blank `body` writes the skeleton `mp draft new` always wrote, so the wizard's draft is written whole in one call instead of rewritten by the client.
A `signature` it names, unless `no_signature` drops it, is recorded in the draft's `signature:` frontmatter as well as spliced into the body, so a later header edit preselects it.
`draft.reply` and `draft.forward` take a `body` too (`mp draft reply --body-file`, `mp draft forward --body-file`): the trimmed text goes first in the reply area, where a person types it, one blank line above the signature block, or above the quote marker when there is no signature, and the rest of the draft is byte for byte the one written without it (`mp_core::draft::prepend_body_text`); it goes in before the id is minted and the index refreshed, so the draft a voice snapshot records holds it, and an absent or blank `body` writes the draft as before.
A `body` that is not a string is `-32602` on all three methods.
It exists for a compose wizard that collects the recipients and the subject *before* the draft is written and keeps them over the ones the builder derived; without it such a client would have to build the draft through the daemon and then rewrite the file behind its back.
A partial object is `-32602`: which fields the override covers is not a thing to leave ambiguous.

**A draft's headers are the daemon's to rewrite.**
`draft.set_headers` is the header edit of an existing draft, the TUI's `ce` and the desktop's recipients dialog, which both rewrote the file in the client before it.
Its `headers` is `{to?, cc?, bcc?, subject?}`: a field it names is rewritten, an empty string clears it, and a field it leaves out keeps what the file has, so a dialog that edits the recipients alone sends no subject.
The body and every other frontmatter key stay byte for byte.
`splice_signature: true` also replaces the body's signature block with the one `signature` and `no_signature` select, resolved as `draft.create` resolves them (none named is the account default), and records the name in `signature:`; without it the body is not touched.
It answers the draft's `DraftLocation`, refuses a `sent` draft with `-32602` (`Cannot edit the headers of an already sent email`), a file that will not parse with `-32010`, and a field that is not a string with `-32602`.
The write reaches clients as the watcher's `draft.changed`, like any other write to the file, and on an account that mirrors its drafts it is a change the next push carries to the server (PERSO-139).
It is declared in `DRAFT_HEADERS_METHOD_SPECS`, an array of its own for the reason `DRAFT_FROM_MESSAGE_METHOD_SPECS` is one.

**A draft's attachment list is the daemon's to rewrite.**
`DraftAttachments` is `{account, id, path, attachments}`, each entry `{index, entry, path, exists}`: the entry as the file spells it, where the send path finds it (`~` against the daemon's home, a relative entry against the draft's directory) and whether a file, or a directory whose regular files a send attaches, is there.
`draft.attach` stores `path` as typed, trimmed, after checks stricter than the TUI's `ta` prompt, which only asks that the path exists; each is a `-32602` with the sentence a user reads: a relative path, a directory, no file there (`No such file: <path>`), and a file the list already names (`<entry> is already attached`).
`draft.detach` removes entry `index` and leaves the file; an index past the end and a list whose lines do not read one entry each are `-32602`.
All three answer the list as the file has it afterwards, refuse a draft that will not parse with `-32010`, and are declared in `DRAFT_ATTACHMENT_METHOD_SPECS`, an array of their own for the reason `DRAFT_FROM_MESSAGE_METHOD_SPECS` is one.

**`draft.html` is the draft as it would be sent, for a browser.**
`DraftHtml` is `{account, id, selector, html, bytes, remote_images}`, where `html` is the `text/html` part `send.draft` would send, built by `send::draft_html_body`, the function the SMTP bytes and the Graph body are both built by: the Markdown body through the send renderer with the `[email]` font, the signature the body already carries (#0099) and no send-time one, and the quoted original of a reply or a forward taken from the companion `.html` beside the draft (PERSO-136).
It is then hardened as `message.html` is, with a UTF-8 charset and the `Content-Security-Policy` meta tag after the doctype (ahead of it when the quote nests meta tags past the stripping's pass limit), because the quote is a sender's markup; `cid:` references in it stay as they are, since the sent message carries no part for them either.
The status is not checked, so a `draft` previews as well as an `approved` one, and nothing validates the recipients.
A file that will not parse is `-32010`, and a rendition over 8 MiB is `-32004 frame_too_large` with `{limit, seen}` and no `fallback`, since no file path serves a draft's rendition.
It is declared in `DRAFT_HTML_METHOD_SPECS`, an array of its own for the reason `DRAFT_FROM_MESSAGE_METHOD_SPECS` is one, and the TUI's `tb` on a Drafts row writes its `html` to a file and opens the browser on it, as the desktop's `tb` on a draft does; the desktop's draft preview also shows it in the reader frame after `tt`, whatever the reader mode.

**`draft.path` is the family's resolver.**
It takes what the user typed (`<id>`, `drafts/<id>`, `mp://<account>/drafts/<id>`) and answers the canonical selector, the canonical path and the current status; which *account* a selector names stays a client-side decision, because `Selector::parse` needs no store.
The status is there because `mp draft approve` needs the *previous* one to choose its line, and the approval's own four keys are frozen.

Every query answers from a fresh scan of the account's drafts directory rather than from the watcher's settled inventory, which is what makes a draft written a millisecond ago addressable: the pre-daemon binary rebuilt the index at the start of every command, and a resolution that waited for a poll plus a debounce would answer "no such draft" for up to a second.
The scan takes no engine lock and opens no store, exactly as the watcher's lookup did.
A file that will not parse has no `id:` and is listed under its stem, as a skip of `draft.list`; every method that addresses one draft (`draft.path`, `draft.preview`, `draft.html`, `draft.set_headers`, the attachment methods, `draft.approve`, `draft.demote`, `send.draft` and a note on a draft) refuses that stem with `-32010` `draft_invalid`, whose message names the line that stops the file, rather than with `-32602` for an id nothing resolves to, because the client that sent the stem is pointing at the very row whose reason it wants to show (PERSO-359).
A key that is no such stem is looked for on the `id:` line of each such file, read as text, so the draft's own id, the one its selector was printed with before the file broke, is refused the same way (PERSO-298).
`draft.validate` answers that stem or id with a report instead, `valid: false` and the refusal's message as its `error`, since an invalid draft is its answer.
The two status mutators fall back to the watcher's inventory when the scan finds neither a row nor a skip, for a file the watcher announced and the scan no longer lists.

**`draft.discard` removes one draft, or sweeps the sent ones.**
The file and its HTML companion move into `drafts/.retired/`, where the drafts mirror reads them as a tombstone and prunes them after 30 days, and the index row goes with the next scan (#0073, PERSO-139).
On an account that mirrors its drafts, a draft that was pushed also has the delete of its server copies queued (`delete_draft`) and its account's runtime asked for a drain, so the copy leaves Outlook's Drafts within seconds; the answer does not wait for it, and a delete the server refuses is retried by the queue.
`force` is required for an `approved` draft and for nothing else, because an approved draft is a queued send and deleting it drops that send; a `sent` draft needs none, since retiring one is the whole point of the sweep.
The refusal is `delete_indexed_draft`'s own sentence, verbatim, and so is the refusal of a draft an outbox row still holds mid-send.
The answer's `status` is the status the draft was in, which is what was discarded.
An id that names no draft that parses may be the stem of a file that does not, which `draft.list` reports as a skip, or the `id:` line such a file still carries: that file is retired the same way, with no status to guard, and answered under its stem with `status: "invalid"`; a key that names no file either is `-32602`.

The `--sent` sweep is a parameter of the same method rather than a method of its own, because one verb over a set is the same verb: `{account, sent: true}` clears every `sent` draft of one account and takes no selector, answering `{account, cleared, kept}` where `kept` is `[{id, selector, error}]`.
The sweep keeps going past a file it cannot remove, so a client prints one line per survivor before its own summary.
`sent: true` beside `id`, `selector` or `force` is `-32602`: a sweep names no draft, so a caller who named one disagrees with themselves.
A sweep invalidates `draft:<account>` rather than one row, which is the family's one command that names no draft.

`draft.approve` and `draft.demote` rewrite the `status:` line and nothing else, re-serialising no frontmatter, so a field the daemon does not model survives.
They publish no event of their own: the watcher notices the daemon's write like any other and publishes the `draft.changed` that carries the new state, so an approval over the socket and an approval in an editor look identical from the outside.

Every `path`, `kept` and `shadowed` field is absolute and under `<data_dir>/accounts/<account>/drafts/`, and nothing in the family names the store, the blobs or the runtime directory.

An unknown account is `-32005` with `{account}`; an account with no store is `-32006` for the two methods that read one (`draft.reply`, `draft.forward`) and never for the eight that read the directory, because a drafts directory is local truth and an account that has never synced still has one.
A `kind` outside the three words, and a `message` that is absent or is not an object, are `-32602`.
An id nothing resolves to is `-32602` with `{account, id}`; a name `draft.create` would overwrite is `-32602` with `{account, name, path}`; a draft already `sent` is `-32602` with `{account, id, status}` for both mutators; a draft that will not parse is `-32010` `draft_invalid` carrying the `draft.invalid` payload.
A sent draft is retired into `drafts/.retired/`, out of the scan, so its id resolves to nothing; when that directory holds a `status: sent` record with the id, every method that resolves a draft id, `send.draft` included, answers "already sent" instead, as `-32602` with `{account, id, status: "sent", sent_at, message_id, sent_copy}` (PERSO-317).
`sent_at` and `message_id` are the record's, `null` when it lacks the field.
`sent_copy` is the selector of the sent copy the account's store holds, `null` when the store is not ready or holds no copy, and the message then names the `Message-ID` instead when the record has one.
A draft the draft mirror retired as `drafts/.retired/<stem>.copy-gone.md` (or `.copy-gone-<n>.md`), because its copy left the server's Drafts folder, was sent or discarded from another machine or mail client, which the mirror cannot tell apart.
With no `status: sent` record of the id, which wins when both exist, every method that resolves a draft id answers it as `-32602` with `{account, id, copy_gone: true}` (PERSO-317).
Its message says the copy left the Drafts folder and that the draft was sent or discarded elsewhere, and names `mp mail search -A <account> --mailbox sent --subject=<subject>`, the server search of the account's sent mail, which drops `--subject` when the record has none.
The subject shares one word with its flag, so a subject starting with `-` is not read as a flag.
A copy that comes back is revived into `drafts/` by the mirror and resolves as a live draft again.
A retired draft that was discarded here rather than sent keeps the plain `{account, id}` miss.
An invalid draft is not a refusal: `draft.validate` reports it and the exit code stays the client's.

### The `sync.*` family

Four methods carry the three commands that need a mail server and no search: `sync.quick`, `sync.full` and `sync.watch` here, and `mailbox.list_server` beside `mailbox.list`. A fifth, `message.list_server`, carried `mp fetch` until both were retired on 2026-10-22 as a duplicate of `mp mail search --mailbox`, which runs on `message.search_server` ([The server search leg](#the-server-search-leg)).

```text
sync.quick          {account, limit?, mailbox?: [str], dry_run?}  -> {operation_id}
sync.full           {account, mailbox?: [str], dry_run?}          -> {operation_id}
sync.watch          {account, mailbox?}                           -> {operation_id}
mailbox.list_server {account}
        -> {account, source, mailboxes: [{name, label, delimiter, attributes, total, unread,
                                          role, policy, key, reason}]}
```

`sync.quick` is the newest UIDs per mailbox and takes a `limit`; `sync.full` is everything the mailbox lists and takes none, because a bounded full pass is a quick pass under another name and a caller who sent one is told rather than quietly given a different pass.
Both are operations rather than commands, and both are `durable`: a sync a GUI started must keep running, and stay watchable, from the CLI window beside it.
`sync.watch` is the exception and is `client_scoped`, because a watch exists to answer one client's question and an interrupted `mp watch` must not leave the daemon holding an IDLE on its behalf.

`account` is a required string on all three and there is no `all_accounts`: a client that syncs several accounts issues one operation per account, in configuration order, because the per-account header, the failure denominator and the exit code are all rendering of a per-account result.
An account that configures neither IMAP nor SMTP is `-32006` with `{account, state: "local_only"}` rather than an operation that does nothing, and a client renders that as its skip line without changing the run's exit code.
An unknown account is `-32005` with `{account}`.
Neither pass requires a local store: a sync is what gives an account one.

A `mailbox` resolves to a configured mailbox as it always did, and otherwise to any folder the account's catalogue holds, by store key, server name or label, whatever its policy (#0141): `mp sync --mailbox Spesen` needs no config entry, and a named folder downloads in full.
Without `mailbox` a pass covers every folder the catalogue syncs, after listing the server once.
A `mailbox` a pass cannot resolve (one the server does not list, a `\Noselect` parent, a name that would shadow a role or the local Drafts) fails the **operation** with `-32602`, naming the account and listing the folders it does know, so a client renders it beside every other per-account failure rather than through a second path.
The refusal arrives before anything opens a socket, and before either drain runs.

A pass whose account is already another engine's *succeeds* and answers `{blocked: true, outcome: null}`: the holder is doing the work, so nothing ran, no session was opened and that is not this operation's failure (#0122).
A pass that ran answers `{blocked: false, outcome: <sync.completed payload>}` and publishes the same payload as a `sync.completed` event, unless it was a dry run, whose counts describe mail that was not ingested and would read to every other client as mail that arrived.
A whole-account `sync.quick` runs the account's tick with its own `limit`.
A whole-account `sync.quick` or `sync.full` that arrives while a tick is running, the scheduler's, the watcher's or another client's, never answers with that tick, which may have read the server before the user's last move or flag landed there (PERSO-258): it waits for that tick to end and then for one that starts after it was asked, which it runs, or joins when another pass that waited on the same tick started it first, so the passes waiting on one tick share a single follow-up.
A pass that joins a tick answers that tick's outcome, which the tick's runner commits.
It never joins a follow-up bounded below its own: a `limit: 150` that finds running the pass a `limit: 2` started after both waited out a tick waits that one out too and then runs its own, so every pass takes at least the messages per mailbox it asked for.
The answer's `joined: {limit}` names the bound of a tick the pass joined when that bound is smaller than the one it asked for, and `mp sync`, the TUI's status line and the desktop's notice then say `Joined the sync of <account> already running, which takes only the newest N messages per mailbox, fewer than this sync asked for; sync again once it is over for the rest`; under the rule above the daemon sends no `joined`, which the clients still render should it arrive.

An account whose one server is its calendar's (a `calendar_backend` and no IMAP, SMTP or Graph mail, PERSO-318) is not `local_only`: its pass is its runtime's tick, which for it is the calendar sync alone, with no drain and no mail pass.
It answers `{blocked: false, outcome: null, calendar: {calendars, upserts, removed, failed}}` (`mp_protocol::calendar::CalendarSynced`, `failed` listing each calendar that failed as `[id, why]` beside the others that synced), publishes `calendar.changed` when the cache moved and no `sync.completed`, and fails the operation with the calendar's own error when the sync failed as a whole (a missing scope, a refused login, the server unreachable).
A `dry_run` or a `mailbox` reaches no calendar, and is `-32006` with `{account, state: "calendar_only"}`, which `mp sync` renders as a skip line like `local_only`'s.
`mp sync` prints `✓ Calendar synced: N calendars, M events updated, K removed` and a `⚠` line per failed calendar, and the TUI's sync keys the same sentence on the status line, where they printed the `local_only` skip and said `IMAP not configured`; the desktop's sync, silent on success like a mail pass, says `Sync of <account> failed: <the calendar's error>`.

Neither answer lists the mail the pass brought in: new inbox mail worth a notification reaches every client as `mail.arrived`, once the blocked senders and the hooks have judged it (PERSO-186, PERSO-306).

Each of the five slots of a tick is one `operation.progress` report whose `phase` is one of `head_outbox`, `head_mutations`, `body`, `tail_outbox`, `tail_mutations`, in that order (#0114).
For the four drain phases, `done` is what the drain completed and `total` what it left behind - still-pending sends, or rolled-back mutations - and both are `null` when the drain had nothing a user would want told.
`message` carries the reason a drain could not run at all, which is a warning and not a failure: the queue is retried on the next tick, so a drain that could not run may not turn a sync that worked into a failed command.
A client that labels a tail report derives the label from the phase name and from nothing else.

`mailbox.list_server` is a query against the server, so it takes no engine lock and reads no store.
`source` is `imap` or `graph`, because the two transports report different things about a mailbox: Graph's folder list carries `total` and `unread`, and IMAP's `LIST` carries `delimiter` and `attributes` and no counts, so the members the server said nothing about are `null` rather than a number nobody measured.
Graph lists the whole folder tree, a child folder as `Parent/Child`, and gives each well-known folder the attribute of its role (`\Inbox`, `\Sent`, `\Drafts`, `\Trash`, `\Junk`, `\Archive`).
`label`, `role`, `policy`, `key` and `reason` are what the daemon's catalogue makes of this very listing against the live config (#0141): the decoded name a sidebar shows, the role the folder holds, how a tick keeps it, the store key its rows carry (`null` for an `ignore` folder) and, for an `ignore` folder, why in words.
Its answer names no file.

This build's watcher is INBOX-only.
`sync.watch` accepts `mailbox` absent or `INBOX` and refuses anything else with `-32602` and `{account, mailbox}`; a client narrows before it calls and says so.
The watch is validated before an id is issued - the account, the mailbox, the transport, the credentials - so a refusal is the call's error rather than an operation that fails immediately, and it succeeds with `{mailbox, changed: true}` the first time the mailbox changes.
A Graph account has no IDLE to offer and is `-32603`.
No timeout crosses the socket: a client that wants to stop waiting calls `operation.cancel`.

### The `hook.*` family

The daemon runs an account's mail hooks itself, after every tick that ingested (#0135); this family is how a client inspects them, checks one against a stored message, and runs one again.
The configuration, the cursor and the sender check are described in [daemon-operations.md](daemon-operations.md#mail-hooks).

| method | kind | params | result |
|---|---|---|---|
| `hook.list` | query | `{account}` | `{account, hooks: [{name, mailbox, mailbox_key, exec, timeout_secs, match, cursor, last_run}]}` |
| `hook.test` | query | `{account, hook, row_id\|id\|selector, mailbox?}` | `{hook, account, matched, fired_before, checks: [{criterion, passed, detail}], payload}` |
| `hook.replay` | operation | `{account, hook, row_id\|id\|selector, mailbox?}` | settles `{account, hook, message_id, outcome, ok, duration_ms, stdout, stderr}` |

`hook.list` takes any configured account, store or not, since the hooks are configuration, except one whose store the daemon is still opening, which is `account_not_ready` with `state: "opening"` because the hook mailboxes resolve through the store's catalogue; `mailbox_key` is the store key the hook's `mailbox` resolves to and `null` for a mailbox the account does not configure, `cursor` is `{armed_at, uidvalidity, last_uid, fired}` or `null` before the runner armed the hook, and `last_run` is `{at, message_id, uid, outcome, ok, duration_ms}` or `null`.
`hook.test` and `hook.replay` address a message the way `message.get` does and need a ready account; an unknown hook, a message the account does not hold and a parameter neither takes are `-32602`.
`hook.test`'s `payload` is the JSON the command would read, with `dir`, `eml_path`, `markdown_path` and every attachment `path` `null`, because a dry run materialises nothing; it runs nothing and moves no cursor, and `fired_before` says whether the hook already fired for that `Message-ID`.
`hook.replay` materialises the message and runs the command in the daemon, with the daemon's environment, exactly as a live run would; a message the `match` table rejects fails the operation with the failing criterion, so a replay cannot get past the sender check a live run faces.
It moves no cursor and records itself as the hook's `last_run` once the hook has a cursor.
`outcome` is `exit N`, `killed by signal N`, `timed out after Ns` or `did not start: <why>`, `ok` is true for exit 0 alone, and `stdout` and `stderr` are the last 4 KiB of each.
A replay is `durable`: a CLI that stops waiting leaves the command running to its own timeout.

### The `sender.*` family

The daemon keeps one list of blocked senders for every account, in `<data_dir>/blocked-senders.json` (PERSO-261, `mp_protocol::sender`).
An entry is a full address (`spam@example.com`) or a domain (`@example.com`), stored trimmed and lowercase and matched case-insensitively against the mailbox addresses of a message's `From`, never an address its display name or a comment carries; a `From` naming several mailboxes matches when any of them does, each mailbox named by its last `<...>` or, with none, by its bare address; a quoted local part that needs no quotes matches its unquoted form (`"john.doe"@example.com` is `john.doe@example.com`); a domain entry matches that domain exactly, not its subdomains.

| method | kind | params | result |
|---|---|---|---|
| `sender.block` | command | `{address, move_existing?}` | `{entry, added, entries, moved: [{account, mailbox, count}], skipped: [{account, reason}]}` |
| `sender.unblock` | command | `{address}` | `{entry, removed, entries}` |
| `sender.list` | query | `{}` | `{entries}` |

`sender.block` adds the entry and, unless `move_existing` is `false`, moves the mail of that one entry in each account's Inbox to the account's Junk folder through the mutation queue, as a `message.move` with `settle: false` does: the row moves at once, the server move is queued, and the account's drain runs it.
`moved` has a row per account whose mail moved, `mailbox` being the store key of its Junk folder; `skipped` has a row per account with a server whose catalogue resolves no Junk folder, whatever `move_existing` says, since neither its existing nor its future mail from the sender moves; neither ever fails the call.
An account whose store the daemon is still opening is in `skipped` too, with the reason `<account> is still opening its store; its Inbox mail from the sender moves to Junk once it is ready` when `move_existing` holds, and left out otherwise: the block does not open that store a second time, and the account's start moves that mail once the store is open, before its `account.state_changed` to `ready` (PERSO-109).
The move is owed in `<data_dir>/blocked-senders-owed.json`, written before the call answers, so a daemon that stops before the account turned ready runs it at its next start; a move that fails stays owed for the start after, and when the owed move cannot be written the reason says the account's Inbox could not be moved.
A local-only account is in neither list.
`added` and `removed` are `false` for an entry that was already on, or not on, the list, and `entries` is the whole sorted list after the call.
An `address` that is neither a full address nor `@domain` is `-32602` with the sentence that says why, as is a parameter neither method takes; an address whose local part needs its quotes (`"john doe"@example.com`) is one, since an entry holds no `"` or space, so a client offers only its domain.
`sender.block` also refuses, with `-32602`, an entry that is one of the user's own addresses (every configured account's `default_from`) or the domain of one, since it would move the user's own mail and every colleague's to Junk: "'me@company.com' is one of your own addresses; blocking it would move your own mail to Junk", "'@company.com' is the domain of your own address me@company.com; blocking it would move your own mail to Junk" (`mp_core::blocklist::checked`, which a client reads to leave such an entry out of its chooser); `sender.unblock` removes such an entry like any other.

After every tick that ran a body, each ready account with a server judges the Inbox rows that arrived since its last scan and moves the ones from a blocked sender to Junk the same way ([architecture.md](architecture.md#watchers)); a message the user moved back to the Inbox after it was judged stays there.
`sender.unblock` only removes the entry and the moves still owed for it: nothing moves back.
An owed-moves file that does not parse never fails an unblock: the daemon logs a warning and leaves the file as it is.
Both writers publish `sender.blocklist_changed` `{entries}` when the list changed, and the mailbox counts of every account whose mail moved.
The daemon publishes `sender.blocklist_changed` while it still holds the list's lock, so the events of two edits made at once leave in the order the edits did, and the last a client hears is the list as it is.
As for a `message.move`, each moved message is announced as a `state.remove` of its Inbox row and the Junk listing as a `state.invalidate` with scope `{"query": "list"}` (PERSO-286), so every client, the one that blocked included, drops the rows from what it holds without reloading on the answer.

### The `note.*` family

A note is a short instruction the user attaches to a received message, to a draft, or to nothing, which asks for a new email (PERSO-315, `mp_protocol::note`).
The daemon keeps every note of every account in `<data_dir>/notes.json`, replaced atomically and private to the user, because the user typed it and the store is disposable; `config.toml` is the user's file and is never written.
A client lists the open notes and hands them to a coding agent as one prompt the daemon renders; the agent works through `mp`, writes drafts, and closes each note with `note.done` and a result the clients show on the mail.
The agent never sends or approves anything, and no method here sends.

| method | kind | params | result |
|---|---|---|---|
| `note.set` | command | `{account?, selector?, id?, text}` | `Note` |
| `note.set_many` | command | `{account?, selectors, text}` | `{notes}` |
| `note.list` | query | `{state?}` | `{notes}` |
| `note.get` | query | `{account?, selector}` | `{note}`, `null` when the mail has none |
| `note.done` | command | `{account?, selector?, id?, result}` | `Note` |
| `note.clear` | command | `{account?, selector?, id?}` | `{removed}` |
| `note.clear_done` | command | `{}` | `{removed}` |
| `note.export` | query | `{ids?}` | `{text, ids}` |
| `note.handoff` | command | `{ids?}` | `{text, ids}` |

A `Note` is `{id, selector?, account, message_id?, draft_id?, text, state, result?, created, updated, from, to, subject, orphaned}`.
A note on a received message is held by its `account` and `message_id`, the `Message-ID` without its angle brackets, and not by a mailbox: it follows the message when it is archived or moved.
A note on a draft is held by its `account` and `draft_id`, and a note asking for a new email carries neither.
When a draft with a note is sent, by any send path, the note moves onto the `Message-ID` the draft went out with, keeping its id, its state, its result and its snapshot, and the daemon publishes `note.changed`, so the note follows the mail into Sent rather than being orphaned with the retired draft.
A client matches a note against its rows by `account` with `message_id` (against `message_key` of the row's `message_id`) or `draft_id`, never by `selector`, which would miss a copy in another mailbox and a UID-qualified twin row.
`selector` is decided at every answer: the full `mp://<account>/<mailbox>/<key>` of the copy in the mailbox the note was set in when that mailbox still holds one, else of the account's first copy, with a UID segment when that mailbox holds the message twice, and the draft selector for a draft; it is never the elided form.
`id` is eight characters, a letter first; `state` is `open`, `handed_off` or `done`; `created` and `updated` are RFC 3339 in UTC, to the millisecond.
`from`, `to` and `subject` are a snapshot the daemon took when the note was set, the account's `default_from` standing as a draft's `from`, so a list and the prompt render without a store read and survive a rebuilt store.
`orphaned` is decided at every answer and never stored: a note on a draft that is no longer in the drafts index, or on a message no mailbox of the account's store holds any more, is orphaned, and so is a note of an account the configuration no longer names.
An account whose store cannot be read now orphans nothing, since its next sync may bring the message back, and its notes keep the selector of the mailbox they were set in.
An orphaned note stays until it is cleared, never deleted silently.

A selector is read in the grammar `mp mail show` takes, its account from its own `mp://<account>/` segment or else from `account`, and one whose mailbox is `drafts` names a draft.
`note.set` resolves it against the account's store, or the drafts directory for a draft, so a note is only set on mail the daemon holds, and keeps the mailbox it found the message in as the hint for the selector its answers print.
At most one note is on a message or a draft, and setting another, through a selector of any of its copies, replaces its text, takes the snapshot again and opens it, keeping its id and its place.
`note.set` with `id` replaces the text of the note with that id, a new-email note included, and opens it again.
With neither `selector` nor `id`, `note.set` adds a new-email note from `account`, which it requires.
`note.set_many` sets the same note on each selector in one write, two selectors of one message counted once, and refuses them all when one does not resolve.
`note.get`, `note.done` and `note.clear` read only the account and the key off a selector and read no store: the mailbox and a UID segment are ignored, so the selector of any copy names the note on its message, and an agent holding a stale `mp://<account>/inbox/<key>` closes the note on a message since archived.
A note needs a text that is not blank, after an edit by id as after any other set; the daemon trims its trailing blank lines and keeps it otherwise as written.
A notes file written while notes also took a preset key still loads: no answer carries the key, and a note that had only a key keeps its empty text, which the clients and the batch prompt show as nothing.
The daemon keeps the key in the file and in the note's synced message until the note is set or edited again, as it is part of the fingerprint that message's `Message-ID` names; dropping it would make every machine refuse the message as holding another version than it names.

`note.list` answers newest first, by when a note was first set, and `state` keeps the notes in that state.
`note.export` renders the batch prompt for every open note, or for the notes `ids` names in any state, in list order, and changes nothing; `note.handoff` renders the same text and marks the open notes among them `handed_off`.
`ids` in the answer are the notes the prompt numbers, in its order, and `text` is `""` when there are none.
`note.done` closes a note in any state with a `result` that is not blank; `note.clear` answers `{removed: 0}` for a note that is not there, and `note.clear_done` removes every done note.

The batch prompt opens with how to read, carry out and close a note (`mp mail show`, `mp draft path` for a draft, `mp notes done`), names `mp draft reply <selector> --body-file -` for answering an email and `mp draft forward <selector> --body-file -` for passing one on, so a note asking for an answer or a forward leaves a draft threaded to the mail, gives what a note asking to review a draft checks (spelling and grammar, fixed in the draft; an attachment the text mentions but the draft lacks; a question from the mail left unanswered; wrong names or dates; the findings posted as the result and nothing changed beyond spelling and grammar), and says never to send or approve.
It then numbers the notes: a selector, the line `From <sender>, subject "<subject>"` or `Draft to <to>, subject "<subject>"`, a line telling the agent the selector names nothing any more for an orphaned note, and the note's text.
A new-email note reads `New email from account <account> (note <id>)` instead of the selector and the headline, followed by the command that writes it, `mp -A <account> draft new <name> --to <address> --subject "..." --body-file -`.
The daemon alone renders it (`src/daemon/notes.rs`, pinned by a snapshot test), so every client hands an agent the same text.

A refusal is `-32602` with a sentence: a blank text, a selector that resolves to no message or draft (the resolver's own sentence), a new-email note with no `account`, an id no note has, a note addressed by both `selector` and `id` or by neither, a blank `result`, and a parameter the method does not take; an account the configuration does not name is `-32005`.
A notes file that does not parse is `-32603`, and the file is left as it is.

Every call that wrote the file publishes `note.changed` with the whole list, `{notes}` newest first with `selector` and `orphaned` decided, so every client redraws its glyphs and its list from the payload; a `note.clear` that removed nothing and a `note.handoff` that marked nothing publish nothing.
The daemon publishes it while it still holds the notes file's lock, so the events of two clients writing at once leave in the order their writes did, and the last `note.changed` a client hears is the file as it is.

The notes reach the daemon on the user's other machine through a folder of each account's own server, `Mailypoppins Notes` (`Folders/Mailypoppins Notes` on Proton Bridge), one message per version of a note (PERSO-373, `src/notes_sync/`).
After every sync body, and after the drafts reconcile, the account's runtime reads the folder, merges each version that beats the file's into `notes.json`, appends each version the folder lacks and removes the messages a later version replaced, each read first as the version its `Message-ID` names, so a message that does not hold it is passed over and left alone, and a read the server refuses ends the pass before it writes to the folder; it publishes `note.changed` when the merge changed the list.
No message of a note goes unless the copy the folder keeps of it was read as its version in the same pass or appended by it, a single copy at the file's own version as much as one of several; when no copy of the file's version reads, the file's version is appended again before anything older goes. A note with one message and nothing under it is not read.
The merge goes note by note on a hybrid logical clock each version carries, `(ms, n)`: a write takes the later of its own time in milliseconds and the clock of the version it changed, and counts `n` up from the version's when that leaves `ms` where it was, else starts it at 0. The later write wins, so two writes in one second follow each other and a machine whose clock runs behind still writes after the version it changed, while two machines' edits made unaware of each other go by their times rather than by how many each made; a tie goes to a tombstone, then to the content's fingerprint. `updated` is the time a client shows. Clearing a note leaves a tombstone in `notes.json` so the clear crosses too, and the tombstone stays in the file and in the folder for good, so a machine away for however long still meets the clear and an edit older than it still loses. Only a tombstone clears a note: a note or tombstone missing from the folder (a message deleted by hand, an append whose answer was lost, a folder deleted and created again) is appended again from the file, never dropped from it.
A note crosses under its account's name, which must therefore be the same in both machines' `config.toml`, and a note on a draft under the draft's server `Message-ID`, which lands it on the draft carrying that `Message-ID` on the other machine; a draft with no server copy keeps its note on its machine.
The folder is no mailbox: the catalogue ignores it, `mailbox.list` leaves it out even with `ignored`, `mailbox.list_server` (`mp mailbox list`) leaves it out of the server's listing, a search across every folder leaves its messages out, and `message.search_server` refuses it as a named mailbox (`-32602`).
`[accounts.notes] sync = false` turns the sync off for one account.
Every writer names the one resource `note:list` in its `affected`.

### The server search leg

Two operations carry every client's server search: the merged search behind the TUI's `ff`, the desktop search bar's server leg and `mp mail search` without `--local` (`LST-08`, `LST-06`), and the `f` that ingests a server-only hit (`LST-09`).

```text
message.search_server {account, query, mailboxes?: [str], limit?, order?, exclude_message_ids?: [str],
                       from?, to?, cc?, subject?, body_query?, filename?, has_attachment?,
                       after?, before?}
        -> {operation_id}
   streams  state.event kind `message.server_hit`, payload {operation_id, seq, hit}
   settles  {account, query, hits, deduplicated, unreachable: [{mailbox, error}],
             coverage: "server"|"local", local_terms: [str],
             local_mailboxes: [{mailbox, reason}], truncated, capped,
             order: "newest"|"oldest", hit_order: [seq]}

message.fetch {account, mailbox, message_id} -> {operation_id}
   settles  {account, mailbox, uid, row_id, selector, already_present}
```

**The search leg is `message.search_server` and not `message.list_server`**, which was taken when it was named: P4-U10 had registered that name for `mp fetch`'s one-mailbox query over `criteria`. Both were retired on 2026-10-22, since `mp mail search --mailbox` asks the same question here.

**It is an operation with streamed hits**, because the overlay fills in as the mailboxes answer.
One `state.event` of kind `message.server_hit` per hit, payload `mp_protocol::listing::ServerSearchHitEvent` `{operation_id, seq, hit}`, where the id is on the payload because a fast retype leaves two searches in flight and a client has to tell their hits apart, and `seq` numbers the hit in its search's stream from 0.
A hit is `mp_protocol::listing::ServerSearchHit`: the envelope the overlay renders, the sidebar `mailbox` label it was found under, the `body_text` the preview pane shows and the `html_body` the `b` key hands to a browser, plus `row_id` and `selector`, which are `null` for a message this account has never ingested.
A server-only hit carries no row and says so with `null` rather than with an empty string, because "not in the store" is the fact every row-dependent key of the overlay branches on.

**`query` is the grammar a user types**, not an engine enum: the overlay holds a parsed `search::Query` and renders it back with `search::to_query_string`, so one parser serves every backend, which is `LST-06`'s whole point.
The field filters are `message.search`'s, under the same names (`body_query` for `--body`), so `mp mail search`'s flags travel as they do for `--local` and build the same query with `search::from_cli`.
`mailboxes` is the mailboxes the caller asked for; absent, the query's own `in:` names the one mailbox, and without that an IMAP search runs in every folder the account syncs (#0141), leaving the counts-only trash, junk and label folders to a search that names them; every client asks for a whole-account search this way.
A Graph search that names neither runs across every folder in one `/me/messages` query, so mail in a folder the account does not configure (an Archive subfolder) matches too, and each hit is listed under the label of the configured mailbox its `parentFolderId` is, else under that folder's display name, both resolved in one `/$batch` per search.
A configured mailbox is named by its sidebar label **or** by its server name, which is one spelling more than `message.list` accepts: the overlay holds a target of `(label, server_name)` and the search grammar's own `in:` directive is matched against both, so the wire takes whichever the caller has in hand rather than making it re-derive the other.
Any other name is a folder on the server, searched under that name and reported under it, the rule mailbox discovery (#0141) brings; a name the server does not list fails that one mailbox into `unreachable` and not the call.
A query the grammar cannot parse is `-32602`, and so is an empty mailbox name.

**`limit` is the number of hits the whole search answers with**, defaulting to 50 (PERSO-175).
The search runs in two passes, so a five-folder search downloads no more than a one-folder search for the same number.
The first pass asks every mailbox for its newest `limit` matches with nothing but the key the second pass downloads by and the two headers the merge reads: on IMAP the UID with `BODY.PEEK[HEADER.FIELDS (DATE MESSAGE-ID)]`, on Graph the message id with `$select=id,internetMessageId,receivedDateTime,parentFolderId`.
The stubs of every mailbox are merged newest first by `Date` and cut to `limit`, and the second pass downloads the survivors whole, mailbox by mailbox: one `UID FETCH (BODY.PEEK[] FLAGS)` per mailbox on IMAP, `/$batch` chunks of twenty on Graph.

**`order` is the order the search cuts and lists in** (PERSO-273), `message.search`'s `SearchOrder`, newest when absent.
Under `oldest` the first pass asks each mailbox for its oldest `limit` instead and the merge keeps the oldest: on IMAP the lowest UIDs, on a Graph listing with no term `$orderby=receivedDateTime asc`, and on a Graph `$search` or Message-ID `$filter`, which take no `$orderby`, every page up to the 1000-result cap, keeping the oldest `limit`; a search the cap stopped answers the oldest of the newest 1000 and settles `capped`.
A mail server gives no relevance score, so `relevance` runs newest first, and the settle's `order` names the order it applied.
The hits stream as each mailbox's survivors land, in no useful order; the settle's `hit_order` lists every streamed `seq` in `order` by `date_sort`, an unparsable date last and equal dates in stream order, and every client lays its hits out by it (`ServerSearchSettled::arrange`) rather than sorting them itself.
A client that shows a local pass's hits above the server's merges the two runs by `date_sort` under `newest` and `oldest` when both passes echoed that order, with the same comparator (`SearchOrder::by_date_sort`) and a tie to the local hit (`ServerSearchSettled::arrange_after`), since a server-only hit is usually mail the account has not synced yet and so the newest; under relevance the server's hits follow the local pass's.
`truncated` is true when a mailbox matched more than `limit` or the merge dropped stubs, and `capped` when Graph's 1000-result `$search` cap stopped a mailbox short of `limit`, which no larger limit gets past.
A client says so under its hits: `mp mail search` prints "More results than the N shown: raise -n to see them." (or the cap sentence), and the TUI footer and the desktop status bar end with the same sentence and a narrower search as the remedy, since neither takes a limit.

**Deduplication is by `Message-ID` and it is the daemon's.**
The local pass has already run when the server leg starts, so the client sends the Message-IDs it is showing as `exclude_message_ids` and the daemon drops a hit that matches one, counting it in `deduplicated`.
The exclusions, the dedup across mailboxes and the attachment post-filter below all run on the first pass, so a dropped hit takes no place under the limit and is never downloaded.
A hit that resolves to a local row is not dropped: it arrives with its `row_id` and `selector` filled in, because it is a row the overlay can act on.

**A mailbox that fails does not fail the search.**
Four folders of answers are worth having when the fifth is refused, so `unreachable` lists the refused ones and the operation still `succeeded`; `mp mail search` prints one `Search in <mailbox> failed: <error>` line per entry on stderr after its results.
A mailbox whose second pass fell short is an entry too, `N of M hits could not be downloaded (<count> <why>, ...)`, beside the hits that did land: a hit expunged or moved between the passes, or one Graph still throttled after three requests paced by its `Retry-After`, is reported rather than dropped.
What does fail the operation is a credential that cannot be resolved, which happens once, before any mailbox is selected.
It also fails when every mailbox refused, its search or its download, no hit landed and the store stood in for none (PERSO-214): there is no answer to give, and settling with zero hits read as "No results found".
The error names the mailboxes and the reason once when they share it (`The server search failed in every mailbox (Inbox, Sent): <error>`), else each mailbox with its own; `mp mail search` exits 1 with it, and the TUI and the desktop show it as a failed search.
An account that configures no server at all is `-32006` with `{account, state: "local_only"}` at the call, the same refusal a sync of it makes.

**The settle says which terms the store answered.**
A plain IMAP server has no search key for `has:attachment`, so the daemon searches without it and keeps the hits the local store marks as carrying an attachment; a message the account has not synced, or one without a `Message-ID`, cannot be among them.
The settle then carries `coverage: "local"` and `local_terms: ["has:attachment"]`, and `coverage: "server"` with `local_terms: []` when the server answered every term, as on Gmail and Graph; the two fields mean what `mp mail search --json`'s do.
A client puts the caveat `mp mail search` prints, `local store only: has:attachment`, after its count, so an empty or short answer does not read as "no such mail"; `mp mail search` also keeps its stderr warning and its `--json` `coverage` and `local_terms`, all read off this settle.

**A mailbox the server cannot search for its charset is searched in the store** (PERSO-214).
A non-ASCII value goes out as a UTF-8 literal under `CHARSET UTF-8`, and a server that cannot search UTF-8 answers `NO [BADCHARSET]`, as TUM's Exchange does in every folder.
The daemon then runs the query against that mailbox's stored rows, once and without trying the server again in another charset, and those rows compete in the merge under `limit` like the server's stubs (`server_search::StoreFallback`).
The settle names the mailbox in `local_mailboxes`, `{mailbox, reason}` with the refusal's sentence ("the server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)"), sets `coverage: "local"`, and leaves it out of `unreachable`; with no store to stand in, the refusal stays an `unreachable` entry.
The caveat after a client's count names each reason once, after any term the store answered (`local store only: the server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)`, `ServerSearchSettled::local_store_note`), and `mp mail search` adds a stderr sentence naming the mailboxes and its `--json` carries `local_mailboxes`.
Proton Mail Bridge takes a search under `CHARSET UTF-8` and answers it, but misses a non-ASCII word in an RFC 2047-encoded header, so `subject:für` found nothing while the mail sat in the store (PERSO-324): on a server whose greeting names Proton Mail Bridge, a query with non-ASCII text in a term matched against the headers (`from:`, `to:`, `cc:`, `subject:` and free text) is answered from each mailbox's stored rows without asking the server, and the settle names the mailbox in `local_mailboxes` with the reason "Proton Mail Bridge misses non-ASCII words in encoded headers"; a mailbox the store cannot answer is asked on the server.
The settle is `mp_protocol::listing::ServerSearchSettled`.

**`message.fetch` is idempotent rather than a refusal.**
A message the account's store already holds answers with that row and `already_present: true`, opening no session at all; the overlay keeps its "Already in the local store" line by branching on the boolean.
A client that raced a sync would otherwise be handed an error for the state it wanted, and the short-circuit runs before the backend is resolved, which is what makes it reachable for an account with no credentials.

The address is `{account, mailbox, message_id}`, which is what a server-only hit has in hand: not a uid, because the store has none for it, and not a selector, because a selector names a row and the point is that there is not one yet.
`mailbox` is the mailbox the hit came from, resolved by role, slug, label or server name as `message.list` resolves one, and the daemon maps it to the server name itself.
Since #0141 it is any folder the server lists, whatever its policy: a hit from a counts-only folder (the trash, a Proton label) or an ignored one (Proton's `All Mail`, an Exchange non-mail folder) is stored under that folder's own key, where its selector and the local search find it, and nothing syncs an ignored folder, so such a row stays as fetched.
A folder the last listing did not have, and one whose name would read back as a role key or the local Drafts (a plain `Sent` beside the folder marked `\Sent`, a server `Drafts`), are `-32602`.
A folder list the daemon cannot read, its read pool's connections all checked out past their wait among the reasons, is `-32603` with the sentence `reading the mailboxes of <account>: ...`, never a folder guessed from the configured mailboxes alone; the server leg of `message.materialise_eml` and of a hit's forward answers the same.
Graph already carries the whole payload and ingests under the synthetic uid derived from the Message-ID; plain IMAP needs the uid the mailbox holds the message under, since a made-up one would be pruned or duplicated by the next sync, so the fetch asks the server for it by `Message-ID` and ingests the raw bytes it got back.

A fetch that ingested a row publishes the mailbox's counts change, so a listing update rides on the `state.invalidate` of `mailbox:<account>/<slug>` with `{"query": "counts"}` that every other ingest travels as.
A fetch that found the message already there publishes nothing, having changed nothing.

Both operations are `durable`: a search a user started must not be torn down because the window that started it went away, and a fetch that has written a row has nothing to be cancelled back to.

### The windowed listing

`message.list_window` reads a run of one mailbox's rows around a place, with the mailbox's total and the run's position, so a list view holds a few hundred rows of a mailbox of any size.
It is a *query*, `durable` and `since: 1`; a client calls it only when the handshake lists it, and lists through `message.list_stream` otherwise.

```text
message.list_window {account, mailbox, view?, anchor, before?, after?, filter?}
        -> {account, mailbox, selector_prefix, total, filtered_total?, position, rows,
            anchor_index, before_cursor, after_cursor, at_start, at_end, as_of}
```

```json
{"account": "work", "mailbox": "inbox", "view": "messages", "anchor": {"id": 3140}, "before": 1, "after": 1}
```

```json
{
  "account": "work",
  "mailbox": "inbox",
  "selector_prefix": "mp://work/inbox/",
  "total": 50000,
  "position": 4119,
  "anchor_index": 1,
  "before_cursor": "dzEAMTc4Mjk5MzQ1MAAzMTQxAHdvcmsAaW5ib3g",
  "after_cursor": "dzEAMTc4Mjg4OTIwMAAzMTM5AHdvcmsAaW5ib3g",
  "at_start": false,
  "at_end": false,
  "as_of": 81234,
  "rows": [{
    "id": 3141,
    "key": "Bericht@example.com",
    "ord": [1782993450, 3141],
    "from": "Ivana <ivana@example.com>",
    "to": "alice@example.com",
    "subject": "Re: Obermeyer Center steering meeting",
    "date_display": "Thu, 2 Jul 2026 13:57:30 +0200",
    "flags": {"seen": true, "answered": true}
  }, {"id": 3140, "...": "..."}]
}
```

The answer is `mp_protocol::listing::MessageListWindow` and the request `MessageListWindowParams`; the fixtures `message.list_window.{request,response}.json` hold both in full.
`account` and `mailbox` are refused as `message.list` refuses them, and the answer echoes the resolved mailbox id.
An account that is not configured is `-32005` (`account_unknown`), "no account named <name> is configured", with `data: {"account": name}`; a configured account without a store to read is `-32006` (`account_not_ready`) with `data: {"account", "state"}`.
A mailbox that is not one of the account's listable mailboxes (the sidebar's, Drafts excepted) is `-32602`, "'<mailbox>' is not a mailbox of <account> (known: ...)", naming every mailbox it could have been.

The rows are a slice of `message.list`'s order, `date_sort DESC, id DESC`.
`anchor` names a gap between two rows: `before` rows are read above it and `after` rows below it, so the row just below the gap, the anchor's own row when it names one, is `rows[anchor_index]`.
It is an object with exactly one of these members:

- `{"edge": "start"}` is the top and `{"edge": "end"}` the bottom.
- `{"id": i64, "ord"?: [i64, i64]}` is just above row `id`, a `ListRow.id` of an earlier answer. When the mailbox no longer holds that row, the gap is the place `ord` names, the `ord` the row had, so a view stays where the row was; without `ord` it is the top.
- `{"date": "YYYY-MM-DD"}` is just above the newest row whose `ord[0]` is at or before the last second of that day in UTC, `23:59:59Z`. The day is a UTC day, the one `message.list`'s `date_sort` text starts with; a client that means a day of its own time zone converts it first. Rows stored without a stamp sort below every dated row, so a day before every dated row puts the gap above them rather than at the end.
- `{"position": u64}` is just above the row at that index of the order; a position at or past `total` is the end.
- `{"after": cursor}` and `{"before": cursor}` hand back a cursor of an earlier answer. Both spellings name the same gap; the request's own `before` and `after` say which way to read.

`before` and `after` are non-negative integers and default to `0`.
`after` is cut to 1 000 (`mp_protocol::listing::LIST_WINDOW_MAX_ROWS`) first and `before` to what is left, so one answer carries at most 1 000 rows whatever was asked.
A request at the end that asks for more than the budget below it therefore reads nothing above: `{"edge": "end"}` with `after: 1000` answers no row, and a client reading up from the end asks `after: 0`.

`before_cursor` names the gap just above `rows[0]` and `after_cursor` the gap just below the last row; both name the anchor's gap when no row was read.
The next page down is `{"anchor": {"after": after_cursor}, "after": 200}` and the next page up is `{"anchor": {"before": before_cursor}, "before": 200}`.
A cursor is the key of a gap, so it stays where it was when rows are inserted or removed around it: walking `after_cursor` from the top lists every row of `message.list` once, in its order, and walking `before_cursor` from the bottom lists them in reverse.
A cursor is opaque, a base64url string the daemon issues and a client hands back unread; it carries the account and the mailbox it was issued for.
A cursor of another account or mailbox, one that does not decode, an empty one or one over 4 096 characters is `-32602`.

`total` is how many messages the mailbox holds, as `message.list`'s.
`position` is the index of `rows[0]` in the order, or of the anchor's gap when no row was read, so the rows are entries `position` to `position + rows.len() - 1` of the whole listing.
`at_start` says nothing is above `rows[0]` and `at_end` that nothing is below the last row.
`as_of` is the daemon's state revision, the one `state.event` carries, read before the rows: a change whose event is at or below it is in the rows.
A change whose event is above it may be in them as well, since the store is read after the revision.
A client holding a window therefore drops every event at or below `as_of` and applies every later one as a repeat-safe edit: an insert of a row it holds is an update, a removal of a row it lacks is nothing.
`unsettled: true` says a change of the account may be in the rows while its `list.patch` still comes above `as_of`: the change was committed before the rows were read and not yet published when they were.
Applying that patch would shift `position` and `filtered_total` a second time for a row above the window, so after an `unsettled` answer the client reads the window again at the first `list.patch` of that mailbox above `as_of`, instead of applying it, and follows the new answer's rule.
The answer omits `unsettled` when it is `false`, and the client then applies every later patch as above.
An older daemon never sends it.
Without `filter` the answer has no `filtered_total`, and `total` is the count of the rows the cursors walk.

Every number of the answer is an integer a double holds exactly (at most `2^53` in magnitude), so a JavaScript client reads it and sends it back unchanged: `id` is a store rowid, `total`, `position` and `anchor_index` are counts, `as_of` a revision counter, and `ord` is bounded as below.
Only a store edited by hand to hold a rowid above `2^53` breaks this.
A row carries no `uid`: a client names a row by `id` and opens it by `key`, and a Graph account's uid is a 63-bit hash of the Message-ID that a JavaScript number rounds.

A row is `mp_protocol::listing::ListRow`: `message.list`'s row without `uid`, `message_id`, `cc`, `reply_to`, `bcc`, `selector` and `date_sort`, with `key` and `ord`, and with every member that is `false` or absent left out.
The members a row always carries are `id`, `key`, `ord`, `from`, `to`, `subject`, `date_display` and `flags`; `from`, `to`, `subject` and `date_display` are `""` when the message carried no such header.
`id` is as `message.list`'s, a row key for this store and session.
`key` is the last segment of the row's selector, already percent-encoded, with the `/<uid>` of a row whose mailbox holds a twin under the same `Message-ID` (PERSO-244).
The row's selector is the answer's `selector_prefix` followed by its `key`; a client joins the two daemon-issued parts and nothing else, and still never builds a selector from a `Message-ID` of its own.
The twins that decide a `key` are read from the whole mailbox just after the rows, outside the rows' snapshot, as a `message.list` with a limit reads them, so a twin stored between the two reads can already shape a `key`.
`ord` is the row's place in the order, `[date, id]`: the integer stamp the mailbox sorts by and the row id.
A row is above another when its `ord` is the greater pair, compared member by member.
`ord[0]` is the `Date:` header's instant in unix seconds, UTC, the instant `message.list`'s `date_sort` spells; a client shows the date by formatting `ord[0]` in its own time zone.
Two values carry no date to show: `0`, a `Date:` header the daemon could not parse (for which `message.list`'s `date_sort` is `""`), and `-9007199254740992` (`-2^53`, `mp_protocol::listing::ORD_UNDATED`), a row stored without a stamp, which sorts below every dated row; a client that wants a date for such a row parses `date_display`.
A `Date:` header with a leap second (`23:59:60`) is stamped on the second before it, so its `ord[0]` reads one second earlier than its header.
`date_display` is the `Date:` header as the store holds it, `""` when the message carried none.
`flags` holds the axes `seen`, `answered`, `forwarded` and `flagged`, each only when set, so a row with no flag set carries `{}` and an absent axis is `false`.
`has_attachments` and `is_invite` are sent only when `true`, and `note` only when the message has one, as `message.list`'s `note`; an absent member reads as `false` or no note.
The `list.patch` events ([Event kinds](#event-kinds)) carry their rows in this same `ListRow` shape, so a window client edits the rows it holds instead of reading the window again.

`filter` narrows the window to the rows the in-list filter keeps ([The filtered window](#the-filtered-window)).
`view` is `"messages"` when absent, and `view: "conversations"` is `-32602` naming the view; a window of conversations is a method of its own, not a view of this one.
Every other member is refused as an unknown parameter.

#### The filtered window

`filter` is the in-list filter, `mp_protocol::listing::ListFilter`: an object of `text` (a string), `flagged` and `noted` (booleans), each optional, nothing else.
It keeps the rows the TUI's filter keeps, by the one rule `mp_core::list_filter::row_matches`.
A row matches `text` when its subject, its sender's display name, its first recipient's display name or its date as the list shows it (the sender's local day, `YYYY-MM-DD`), each lowercased with Rust's Unicode rules, contains the text lowercased the same way; an empty subject is matched as `(no subject)`.
Lowercasing folds nothing else, so `STRASSE` does not match `Straße`.
`flagged: true` keeps the rows whose `flags.flagged` is set and `noted: true` the rows with a note; the members combine as an and.
A member that is `null` or absent is no condition, and `filter: null` is no filter.
`text` is at most 1 024 characters (`mp_protocol::listing::LIST_FILTER_MAX_CHARS`); a longer one, a member of another type or an unknown member is `-32602`, the last naming the member.

A filtered answer windows the kept rows as an unfiltered one windows the mailbox.
`position`, `anchor_index`, `at_start`, `at_end`, the cursors and the `{"position": n}` anchor count the kept rows, in `message.list`'s order; walking `after_cursor` from the top lists every kept row once.
`filtered_total` is how many rows the filter keeps, and `total` stays the mailbox's count.
An `{"id"}` anchor on a row the filter drops is the gap where that row would sit, as an anchor on a removed row with its `ord` is, so a view keeps its place when a filter is typed.
A cursor names a gap of the whole order, so a cursor issued with one filter is valid with another or with none.
A filter that keeps every row, such as `{}`, answers as no filter does and adds `filtered_total`, equal to `total`.

The text rule needs the shown forms (display names out of address headers, the date out of the `Date:` header) and Rust's case folding, which SQL does not have, so a filtered read walks the mailbox's rows once in the daemon, on a blocking thread, with none of the filter in the SQL.
It reads the subject, sender, recipient, date and flags of every row and tests each in Rust, then reads the window's rows by id in the same snapshot; its cost grows with the mailbox, not with the window.

#### The ids of a filtered listing

`message.window_ids` answers the id of every message of one mailbox that a filter keeps, in `message.list`'s order, so select all acts on what the user listed without holding the rows.

```text
message.window_ids {account, mailbox, filter?} -> {account, mailbox, total, ids, as_of}
```

It is a *query*, `durable` and `since: 1`.
`account`, `mailbox` and `filter` are taken and refused as `message.list_window` takes them; without `filter` the ids are every message of the mailbox.
`total` is the mailbox's count, `ids` the kept rows' `ListRow.id`s, and `as_of` the revision read before the ids, as a window's.
The answer has no `unsettled`: a client keeping the ids applies a later patch as set edits (an insert adds the id when the row passes its filter, a remove drops it), which are repeat-safe, and takes `total` from the patch, which carries the mailbox's count after the change; nothing in it is shifted.
The answer is `mp_protocol::listing::MessageWindowIds` and the request `MessageWindowIdsParams`; the fixtures `message.window_ids.{request,response}.json` hold both.
The ids are one frame: at about 8 bytes an id, a mailbox past about two million messages breaches the 16 MiB response cap and is `frame_too_large` (`-32004`).

A daemon serves `filter` and `message.window_ids` together, so a client that finds `message.window_ids` in the handshake's capabilities may send `filter` to `message.list_window`.
An older daemon refuses `filter` as an unknown parameter (`-32602`) and lacks `message.window_ids`; a client that does not see the method filters the rows it holds itself.
An older client sends neither, and its answers are unchanged.

### The streamed listing

`message.list_stream` lists one whole mailbox to the calling connection in chunks, so a mailbox past the response cap opens (#0138).

```text
message.list_stream {account, mailbox}
        -> {operation_id, account, mailbox, total}
   streams  notification `message.rows`, params {offset, operation_id, rows: [...]},
            on the calling connection only
   settles  operation.finished {operation_id, state, result: {account, mailbox, total}}
```

It is a twin of `message.list` named after how it differs, on the pattern of `message.search_server`, and a method of its own rather than a changed `message.list`: a client that requires it gets `capability_missing` from an older daemon at the handshake instead of a wrong answer at the first mailbox open.
`message.list` stays as it is for bounded calls.

`account` and `mailbox` resolve and refuse exactly as `message.list` resolves and refuses them: `account_unknown`, `account_not_ready`, `-32602` naming the known mailboxes, Drafts refused.
Any other parameter is `-32602`: there is no `limit` and no `projection`, because the method exists for the whole mailbox in the `list` projection and a bounded or envelope listing is `message.list`.
The daemon reads the whole mailbox before it answers, so every refusal is the call's own error and no operation id is issued for a call that cannot succeed, the `sync.watch` precedent of validating before the id.
`total` is the row count of that one read and therefore exactly the number of rows the stream carries.

Each chunk is a `message.rows` notification, `mp_protocol::listing::MessageRowsChunk`, whose `rows` are `message.list` rows byte for byte, `selector` and `date_sort` included, so a client decodes them with the code it already has.
`offset` is the position of the chunk's first row in the stream and not a request parameter: nothing lets a client ask for a page.
Rows travel newest first, in the order `message.list` answers; offsets are contiguous, starting at 0, and the last chunk ends at `total`.
A chunk closes once its encoded rows reach 1 MiB, the last one may be short, and a mailbox of zero rows streams no chunk at all and settles with `total: 0`.
A client that sees a gap in `offset`, a row past `total`, a chunk that does not decode as `MessageRowsChunk`, or a success whose rows do not sum to `total` holds a broken stream, reports a protocol error and keeps the list it had.

The chunks are not `state.event` kinds, unlike `message.server_hit`.
A lifecycle event reaches every bootstrapped connection, so one mailbox open would push the whole mailbox to every client; it would sit in the 4 MiB outbound queue, which five chunks overflow; and it would take a revision from the dense counter, which a chunk has no use for.
They go to the connection that called and to no other, and `state.event` frames from other changes may interleave between them.

On the calling connection no `message.rows` frame of an operation follows that operation's `operation.finished`.
For `succeeded` and `failed` every chunk precedes the finish.
For `cancelled` the finish can come first, since a cancel settles the operation the moment it is dispatched, and the daemon drops the chunks it has not written yet: a cancelled stream delivers some prefix of the rows, possibly none, and nothing after its finish.
A client treats any finish other than `succeeded` that arrives before `total` rows as no listing and discards the rows it collected.

The store read happens before the answer, so a stream cannot fail on the store.
What remains is `operation.cancel`, a disconnect, a daemon shutdown, and a single row whose own encoding exceeds the response cap minus the envelope, which fails the operation with `frame_too_large` and `{limit, seen}` in the finished event's `error` instead of writing a frame the client's decoder would cut the connection on.
The method is `client_scoped`: the rows are addressed to one connection, and once it is gone nobody can read them.
The calling connection has to be subscribed to see the finish, as for every operation; the method does not refuse an unsubscribed caller.
The listing does not depend on the finish: once the contiguous rows reach `total`, at once for `total: 0`, the stream is complete and `mp-client` answers it without waiting, so a client that streams after a reconnect but before its `state.bootstrap` is served still gets its listing.
A finish that arrives afterwards is an ordinary event whose revision moves the watermark; the finish is what settles a stream that falls short of `total`.

### The conversation listing

`message.list_conversations` lists one mailbox as conversations, one row per conversation with a member in the mailbox, on the stream of `message.list_stream` (#0142).

```text
message.list_conversations {account, mailbox}
        -> {operation_id, account, mailbox, total}             total = conversations
   streams  notification `message.conversations`,
            params {offset, operation_id, rows: [ConversationRow]},
            on the calling connection only
   settles  operation.finished {operation_id, state, result: {account, mailbox, total}}
```

A method of its own rather than a parameter of `message.list_stream`, for the reasons that method is one: a client that requires it learns at the handshake that an older daemon lacks it, and `message.rows` keeps one row shape.
Every rule of [The streamed listing](#the-streamed-listing) holds unchanged: the parameters and their refusals, the whole read before the answer, the 1 MiB chunks, the contiguous offsets, the oversized-row failure, the order of chunks and finish, `client_scoped`, and the cancel behaviour.
The answer is `MessageListStreamStarted` with `total` the number of conversations, and each chunk is a `message.conversations` notification, `mp_protocol::listing::ConversationRowsChunk`.

A conversation is the set of rows ingest gave one `thread_id`, across every mailbox; a row ingest gave no `thread_id` is a conversation of one, keyed by its `Message-ID`.
The rows of the account's `drafts` mailbox are excluded from every field below.
A row is `mp_protocol::listing::ConversationRow`:

```json
{
  "count": 2,
  "date_display": "Thu, 2 Jul 2026 15:02:11 +0200",
  "date_sort": "2026-07-02T13:02:11",
  "flagged": false,
  "has_attachments": false,
  "has_draft": true,
  "latest": {"id": 3141, "uid": 1846, "subject": "Re: Obermeyer Center steering meeting", "...": "a message.list row"},
  "mailboxes": ["inbox", "sent"],
  "member_ids": [3141],
  "participants": ["alice@example.com", "Ivana <ivana@example.com>"],
  "thread_id": "<Bericht@example.com>",
  "unread": 0
}
```

- `thread_id` is the `messages.thread_id` the members share, which `message.thread` and a client's selection hold the row by.
- `date_sort` and `date_display` are the newest member's, across every mailbox: a reply sent today lifts an inbox conversation to the top of the inbox.
- `latest` is the newest copy of a member in the listed mailbox, a `message.list` row byte for byte; its `subject` is the row's subject.
- `member_ids` are the `messages.id` of every member row in the listed mailbox, newest first, two copies of one `Message-ID` included, since each is a server copy an action on the row has to reach.
- `count` is the conversation's messages across every mailbox, one per `Message-ID`, the dedup `message.thread` applies.
- `unread` is the `Message-ID`s with an unseen copy in the listed mailbox, the members marking the row read acts on.
- `participants` are the members' `From:` headers verbatim, one per address compared case-insensitively, newest first, at most five.
- `mailboxes` are the distinct mailboxes the members live in, sorted.
- `has_attachments` is true when any member, in any mailbox, has one; `flagged` when a member in the listed mailbox is flagged.
- `has_draft` is true when a draft of the drafts index, not yet sent, answers or forwards a member, matched by `Message-ID`.
- `note` is the most pressing state among the notes on the members, in any mailbox (PERSO-315): `open` before `handed_off` before `done`, absent when no member has a note; `latest.note` stays the latest message's own.

The stream is ordered by the conversation's `date_sort` descending, then by `latest.id` descending.
A draft never makes a conversation appear: a conversation is listed in a mailbox one of its messages lives in, and Drafts is refused as `message.list` refuses it.
The sidebar counts stay per message and this method moves none of them.
A conversation's expansion is `message.thread` with `prefer_mailbox` and `include_drafts` ([Read-only methods](#read-only-methods)).

### The server calendar

PERSO-200 gives every account a calendar view over two sources: the server calendar of an account whose `calendar_backend` is `graph`, `ews` or `caldav`, cached by the daemon over a rolling window of one month back and twelve months ahead, and the iMIP invitation mails every account holds.
The wire types are `mp_protocol::calendar`; an event is `CalendarEvent`, the neutral model `mp_core::calendar_model::Event` key for key plus an optional `source` and, on an invitation mail's series, `cancelled_instances`, the `RECURRENCE-ID`s its organizer cancelled one by one, the agenda row's own list (PERSO-346).

`calendar.list` `{account?}` -> `{calendars: [CalendarInfo]}` is a query.
A row is `{account, id, name, color, is_default, can_edit, visible, backend, features}`, `color` `null` when the server names none and `backend` the account's `calendar_backend` as the configuration spells it.
`features` lists what the backend lets a client do beyond reading and answering, so a client greys out what an account lacks: `write`, `online-meeting`, `propose-time`, `free-busy` and `server-reminders` (PERSO-255), each listed once the daemon serves it there.
This build serves `write` (`event.create`, `event.update`, `event.cancel` and `event.delete`), `propose-time` (`event.respond`'s `proposed_time`), `free-busy` (`calendar.freebusy`) and `server-reminders` (a dismissal or a snooze written through) on every Graph calendar, `online-meeting` (a Teams link on a new event) on one whose `allowedOnlineMeetingProviders` names `teamsForBusiness`, and none on the invitation calendar, which answers `[]`.
A mailbox without a Teams licence answers that list empty and Graph drops a request for a meeting link there without a word, so its calendars list no `online-meeting` and a client hides or disables its Teams toggle on them.
An account with a backend lists its server calendars in the server's order, as the last sync stored them, so an account that never synced lists none.
Every account holding an invitation mail lists one more, the virtual invitation calendar `{id: "imip", name: "Invitations", backend: "none"}`, so its events can be hidden like a server calendar's.
Its events are the invitations mailed to the account, one per event, from every folder but the account's Trash and Junk (PERSO-347): an invitation thrown away is off the calendar unless a copy of it sits in another folder, while a cancellation or a reply in the bin still counts.
Without `account` it answers every account with a store, in configuration order; a named account is refused as `message.list` refuses one.
An account whose store the daemon is still opening is left out of an answer without `account`, as `calendar.view` and `calendar.reminders` without `accounts` leave it out, rather than failing the read of the others (PERSO-109): a client reads the calendar again at the account's `account.state_changed` to `ready`, and `mp calendar list`, `view` and `reminders` without `-A` wait first until `account.list` reports no account `opening`.

`calendar.set_visibility` `{account, calendar, visible}` -> `{account, calendar, visible}` is a command: it shows or hides one calendar of `calendar.list`, `imip` included, affects `calendar:<account>/<id>` and publishes `calendar.changed`.
The preference is local, kept apart from the cache, and survives `calendar.rebuild` and a store rebuild; a calendar `calendar.list` does not name is `-32602`.

`calendar.view` `{start, end, accounts?, calendars?, include_hidden?, zone?}` -> `{range, zone, window, events: [CalendarEvent]}` is a query (`CalendarViewParams`, `CalendarViewResult`).
`start` and `end` are RFC 3339 with an offset, `end` exclusive and at most 400 days after `start`; `range` answers them as UTC instants.
`accounts` defaults to every account with a store, `calendars` filters on calendar ids, `include_hidden` adds the hidden calendars' events, and `zone`, an IANA zone defaulting to the daemon's own, places an all-day event's midnights and reads an invitation's floating times.
`window` is the range the server cache holds today; a range beyond it answers what the cache still has there, which is nothing once the window has moved past it, and an invitation mail's event is answered wherever it falls.
The events are sorted by start, an all-day event first on its day, then by summary, account and id.
An event carries what it is to its series as `kind` (`single`, `series-master`, `occurrence`, or `exception` for an occurrence changed apart from its series), and its series rule in words as `recurrence` (`Weekly on Wednesday`), which an occurrence takes from its series master.
It says whether it is an online meeting (`is_online_meeting`, which Graph can say before the join link `online_meeting_url` exists) and on which service (`online_meeting_provider`: `teams-for-business`, `skype-for-business` or `skype-for-consumer`, absent for none), whether the organizer lets attendees propose a new time (`allow_new_time_proposals`) and asks for an answer (`response_requested`), both `true` when absent, and the `transaction_id` of the create that made it, when an app created it with one.
An attendee carries the time they proposed instead as `proposed_time` `{start, end}` (`CalendarTimeSlot`, RFC 3339 instants in UTC), which the server shows the organizer.
An invitation mail's event has the id `imip:<row_id>`, the calendar `imip`, the `UID` `row:<row_id>` when the invitation carries none, the instants of a zoned time labelled `UTC`, the human-readable recurrence summary of the agenda row as its `recurrence`, the kind `exception` when it names a `RECURRENCE-ID` (iMIP names an occurrence only to change it) and `series-master` when it carries a rule, and `source` `{kind: "imip", row_id, selector, subject}`, the message a client opens; an invitation with no start is left out.
An invitation mail's event whose `UID` and `RECURRENCE-ID` a cached server event of the accounts in view also carries is left out: the server copy wins, whether or not its calendar is shown and wherever it sits in time; server events are never deduplicated against one another.

`event.get` `{account, event}` -> `{account, event: CalendarEvent, series?}` (`EventGetResult`) is a query answering one cached server event, a series master the series cache holds (kind `series-master`, which no view lists; the form on a whole series is filled from it), or an invitation mail's event (`imip:<row_id>`), whose floating times are read in the daemon's zone; an id none knows is `-32602`.
On an occurrence and on a series master it adds `series` `{master_id, summary?, recurrence?}` (`CalendarSeries`) from the series cache: the master's id always, its summary and its structured rule when the cache holds them.
The rule (`CalendarRecurrence`) mirrors `mp_core::calendar_model::Recurrence`: `frequency` (`daily`, `weekly`, `monthly`, `yearly`), `interval`, `weekdays` (`monday` to `sunday`, empty when the pattern names none), `day_of_month`, `week_index` (`first` to `fourth`, `last`, set on a rule by weekday), `month`, `first_day_of_week`, the range's `start` date, and `until` (a date, inclusive) or `count`, neither for a series without end.

`event.respond` `{account, event, response, comment?, send_response?, proposed_time?}` (`EventRespondParams`) is an operation that answers an invitation, `response` being exactly `accept`, `tentative` or `decline` and `send_response` `true` when absent.
A server event is answered through the account's backend, Graph's `accept`, `tentativelyAccept` or `decline` with `comment` and `sendResponse`, after which the daemon syncs the account's calendar at once.
An invitation mail's event (`imip:<row_id>`) is answered with the iMIP reply `calendar.rsvp` sends, the comment following the reply's one-line body; `send_response: false` is `-32602` there, because the iMIP path keeps no answer of its own and reads the user's answer back from the reply mail it sent.
The refusals come before the operation starts: the `ANO-4` sentence on an invitation mail's event of a Graph account, `-32602` for a server id on an account without a backend, and, on an account whose sign-in lacks the calendar scope, `-32603` with the re-login prompt `calendar needs a re-login (mp config oauth2-login -A <name>)` and `data` `{account, missing_scopes}`, without a call to the server.
A non-blank `comment` with `send_response: false` is `-32602` on every backend, before any server call: an answer nobody is told of has no one to read a comment, and Graph refuses the pair with HTTP 400.
A tentative or a decline of a server event may propose a new time (PERSO-255) as `proposed_time` (`EventProposedTime`) `{start, end?, duration?, zone?}`.
The times take `event.create`'s forms and are read in `zone`, else in the event's own zone (the daemon's local zone for an all-day event).
A start alone keeps the event's length when it has the event's form; a bare date alone on a timed event proposes that day, and a time alone on an all-day event is refused.
Bare dates propose whole days from midnight in the zone.
The proposal goes to Graph as the answer's `proposedNewTime`, a timeSlot in the wall time and Windows name of that zone.
Exchange mails the organizer an iCalendar `COUNTER` ("New Time Proposed: ...") with the comment.
A proposal is refused before the operation starts, `-32602`: with `accept`, with `send_response: false`, on an invitation mail's event (mp builds no iCalendar `COUNTER` for the iMIP path), on an event the cache does not hold, a cancelled one, one the user organizes (who moves it with `event.update` instead), one whose `allow_new_time_proposals` is `false`, on a calendar whose backend lacks `propose-time`, at the time the event already has, and at a time that does not read.
The organizer sees a proposal as the attendee's `proposed_time` on the event and takes it with `event.update` of the event's `start` and `end`, which sends every attendee the update; no method of its own does it.
It settles `EventRespondResult` `{account, event, response, comment, send_response, via, delivered, proposed_time?, refused?, queued?, parked?}`, `via` `server` or `imip`, `delivered` whether the organizer was told (`send_response` through the server, the reply's delivery through iMIP), `proposed_time` the proposed slot as RFC 3339 UTC instants, and `refused`, `queued` and `parked` the organizer an iMIP reply did not reach yet, with the reason, as `event.update` names an attendee; every settled answer publishes `calendar.changed`.
An answer failed (`EventRespondResult::failed`, which every client reads) only when its reply was to reach the organizer, did not and does not wait in the outbox to, on an invitation mail's event, which only the reply records: a reply that waits (`queued`) goes out with a later sync, and on a CalDAV server that does not schedule the answer is on the server whatever became of its reply, so a client names the organizer under the answer instead of failing it (PERSO-348).
`calendar.rsvp` stays as the iMIP path's own address, unchanged, and no client answers through it any more: `mp event respond`, the TUI's respond overlay and the desktop app's event card answer through `event.respond` (PERSO-200), and the desktop app asks `calendar.rsvp` with `{account}` alone only to read the refusal its new invitation form shows on a Graph account.

`event.create` `{account, calendar?, transaction_id?, event}` (`EventCreateParams`) is an operation that creates an event in the account's server calendar, `calendar` its default calendar when absent; it answers `{operation_id, transaction_id}` (`EventCreateStarted`) at once.
`event` (`EventInputParams`) is `{summary, start, end?, duration?, zone?, all_day?, location?, body?, attendees?, online_meeting?, reminder?, show_as?, sensitivity?, allow_new_time_proposals?, recurrence?}`.
`start` and `end` take the forms `send.invite` reads: a time with an offset, a wall-clock time read in `zone` (an IANA zone, the daemon's own when absent), or a bare date for an all-day event, whose `end` is its last day, included; `duration` (`1h30m`, `PT1H30M`) replaces `end`, whole days on an all-day event, and an all-day event with neither is one day.
`all_day: true` insists on bare dates and `false` on times.
An attendee is `{email, name?, role?}` (`EventAttendeeInput`), `role` one of `required` (the default), `optional` or `resource` for a room mailbox; the server sends each one the invitation.
`reminder` is minutes before the start, `null` for none, and absent for the mailbox default; `show_as` is `free`, `tentative`, `busy`, `oof` or `working-elsewhere`, `sensitivity` `normal`, `personal`, `private` or `confidential`, and `online_meeting: true` provisions a Teams meeting.
An all-day event's midnights go to Graph in the Windows name of `zone`, so the event covers that zone's days exactly.
`recurrence` (`CalendarRecurrence`) makes a series, the patterns Outlook's repeat menu offers: `daily`; `weekly` on `weekdays`; `monthly` on `day_of_month` or, with `week_index`, on the first to fourth or last of `weekdays`; `yearly` on `day_of_month` of `month` or, with `week_index`, on that weekday of `month`; every `interval` (1 to 99) of them, ending on `until` (inclusive), after `count` occurrences (1 to 999) or never.
What the pattern leaves out comes from the event's first day in its zone: the weekday of a weekly rule, the day of a monthly rule by date, the weekday of a rule with `week_index`, and the month and day of a yearly one; a weekly rule's week starts on Monday unless `first_day_of_week` names another, and the range starts on that first day whatever `start` says.
The rule goes to Graph as its `patternedRecurrence`, the range held in the Windows name of the event's zone (`recurrenceTimeZone`); Graph moves the series' start to the first day the pattern names, so a weekly series created on a day it does not name starts on the next one.
A rule the model cannot hold is `-32602` with its sentence: weekdays on a daily rule, weekdays without `week_index` on a monthly one, a month on a monthly one, a day the month lacks, both `until` and `count`, an `until` before the first day.
A recurring create settles with the series master (kind `series-master`, its rule in words as `recurrence`), which enters the series cache; the sync right after the create brings its occurrences, which Graph's delta carries in its first round.
`transaction_id` is the client's id for the create, minted by the daemon when absent (`mp-` and 32 hex digits) and sent to Graph as `transactionId`: the CLI, the TUI and the desktop app mint it before the first call, so a retry carries the same id even when the first answer never came, and the server holds one event however often the create arrives.
The operation settles at once with an event the cache already holds under that transaction id when the event matches this create's fields, without calling the server, and patches that event with them when the retry changed them; a recurring create looks for its series by the master's transaction id instead, and its rule must match too.
Otherwise it posts the event, and a Graph `ErrorDuplicateTransactionId` (a repeat whose fields changed) adopts the event the first create made and patches it the same way.
A second create with the same id waits until the first has settled, and one that names another calendar or account than the event it finds is refused with a sentence naming the calendar that holds it, since a create moves no event.
The patch makes the event match the create: a location, description or attendee list the retry left out is cleared, show-as, sensitivity and new-time proposals go back to the server's defaults, and a reminder left to the mailbox default stays as it is.
No patch takes back a series' repetition or an online meeting, so a retry that turned either off is refused before anything is written, with a sentence naming the event and its calendar (`calendar_backend::retry_patch`).
The server's answer enters the cache under the account's calendar lock before the immediate sync, which publishes `calendar.changed`; nothing is written to the cache before the server answers.
The refusals come before the operation starts: `-32602` for an account without a backend, for an event typed wrong (the sentence names what), for a calendar `calendar.list` does not name or one whose `can_edit` is `false`, or, with none named, an account whose calendars have not synced and so has no default, and for `online_meeting: true` on a calendar without `online-meeting` (`The calendar <name> of <account> offers no Teams meetings (the mailbox has no Teams licence)`), and `-32603` with the re-login prompt for a sign-in without the calendar scope.
It settles `EventWriteResult` `{account, event, transaction_id, invited}`, `event` the created `CalendarEvent` and `invited` the addresses the server sent the invitation to.

`calendar.freebusy` `{account, addresses, start, end, zone?, interval_minutes?}` (`CalendarFreeBusyParams`) is a `client_scoped` operation that asks the server when people and rooms are busy, Graph's `POST /me/calendar/getSchedule`, which the calendar scope covers; it answers `{operation_id}` at once and writes nothing.
`start` and `end` are a bare date (its midnight in `zone`; an `end` date is the last day, included), a wall-clock time read in `zone`, or RFC 3339 with an offset; `zone` is an IANA zone, the daemon's own when absent, and `interval_minutes` the slot length, 30 when absent.
The daemon asks about the account's own address first, then each address of `addresses` once, compared without case.
It settles `CalendarFreeBusyResult` `{account, start, end, interval_minutes, schedules}`, `start` and `end` the range as UTC instants and one `CalendarSchedule` `{address, view, items, error?}` per address in that order.
`view` is one digit per slot from `start` (`0` free, `1` tentative, `2` busy, `3` away, `4` working elsewhere, `?` unknown), and `items` (`CalendarScheduleItem` `{start, end, status, subject?, location?}`) the blocks that are not free in start order, `status` one of `free`, `tentative`, `busy`, `oof`, `working-elsewhere` and `unknown`, `subject` and `location` only where the person shares them.
An address the server has no free/busy for (outside the organisation, or a mailbox it does not know) carries `error`, Graph's message and code (`Proxy web request failed (5016)`), with an empty `view` and no items, and the other schedules stand.
The refusals come before the operation starts.
An unknown account is `-32005` and one without a store `-32006`, as every read makes them.
These are `-32602`: an account without a calendar backend, a backend whose `features` lack `free-busy`, an account whose synced calendars all lack it because their server answers none (a CalDAV principal that names no schedule outbox, PERSO-348: `The calendar server of <name> answers no free/busy for it: a CalDAV server does so only through the schedule outbox its principal names (RFC 6638), and this one names none`), an unknown zone, a `start` or `end` that does not read, an address without an `@` or with whitespace, a query left with no address, and more than 20 addresses, the account's own included.
A range whose end does not come after its start or that runs past 61 calendar days of the query's zone, and a slot outside 5 to 1440 minutes or longer than the range, are `-32602` as well.
The slot lengths are Graph's own limit; the 61 days stay a day under Graph's 62 days of elapsed time, which 62 calendar days across the autumn clock change exceed by an hour.
A sign-in without the calendar scope is `-32603` with the re-login prompt.
A cancel, or the close of the connection that asked, drops the query, even while the server call runs.

`event.update` `{account, event, scope?, fields}` (`EventUpdateParams`) is an operation that changes a server event the cache holds, or an invitation mail the account organised (below); it answers `{operation_id}`.
`fields` (`EventPatchParams`) has the keys of `EventInputParams` with patch semantics: an absent key stays, a present one changes, `null` clears `location`, `body` or `reminder`, and an empty text clears `location` or `body` too; `attendees`, when present, is the whole new list, which the server turns into updates for the attendees that changed.
A new time is read against the event's current one, in the event's own zone unless `zone` names another: a new `start` with no `end` or `duration` keeps the event's length, an `end` or a `duration` alone keeps its start, a `zone` alone keeps its wall time, and `all_day` switches the form.
The server sends the attendees an update; a patch names only what the client changed, so a change made in Outlook to another field survives.
The server's answer replaces the event in the cache under the account's calendar lock before the immediate sync, and the operation settles `EventUpdateResult` `{account, event, scope?}`, `event` the `CalendarEvent` as the server holds it.

The three changes take `scope` for a recurring event: `occurrence` or `series`, which an occurrence's id needs; a series master's id is the series, and a single event takes none.
`occurrence` writes to the occurrence's own id, which it keeps when the change makes it an exception (Graph's `type: exception`).
`series` writes to the master's id from the series cache and reads the change against the master's own values, so a new start moves the series' first occurrence.
`fields.recurrence` replaces the series' rule, read as `event.create`'s against the series' first day (the new start's when the change names one), and only in the `series` scope.
A change of the series' time or rule resets the occurrences changed on their own, as Outlook does; a change of anything else reaches every occurrence but the fields an exception changed.
An update in the `occurrence` scope settles with the occurrence, in the `series` scope with the master (kind `series-master`); every result names its `scope`, absent on a single event.
Graph's delta re-sends a series' occurrences after a change to its master but never names an occurrence that left it (one cancelled or deleted, or one a new rule no longer places) (`.agents/research/2026-11-04-graph-recurrence-probes.md`).
The write-through therefore removes a cancelled or deleted occurrence from the cache, and a cancelled or deleted series with every occurrence and its series row.
An updated series goes into the series cache with its calendar's sync token dropped, so the sync right after the change is a baseline of that calendar's window; an `event.create` retry that patches the series it made does the same.
A change made elsewhere reaches the cache through the sync: a removed master takes its cached occurrences and its series row along, and a series the delta re-sends with some of its occurrences keeps only the ones that came.
Graph's `ErrorOccurrenceCrossingBoundary`, an occurrence moved onto or past the day of its neighbour, fails the operation with `An occurrence cannot move to or past the day of the next or previous one`.

`event.cancel` `{account, event, scope?, comment?, occurrence?}` (`EventCancelParams`) is an operation that cancels a meeting the user organizes: the server sends every attendee the cancellation, with `comment` when given, and the meeting leaves the calendar; in the `series` scope the whole series does, its master cancelled.
It settles `EventCancelResult` `{account, event, notified, scope?}`, `event` the id the call named and `notified` the addresses the cancellation went to, rooms included.
`event.delete` `{account, event, scope?}` (`EventDeleteParams`) is an operation that deletes an event without telling anybody: one without attendees, or the user's copy of a meeting its organizer cancelled; it settles `EventDeleteResult` `{account, event, scope?}`.
A cancel or a delete removes the event from the cache under the account's calendar lock before the immediate sync, and one the server no longer holds (404) counts as done.
The cache remembers each cancel and delete it removed for seven days (`calendar_removed_events`, with its scope; a series' removal under the id the call named and under its master's), so a retry of the same call in the same scope (or naming none) once the event left the cache, by a client whose operation vanished, settles at once with the first call's result without reaching the server.
The button the user presses says whether people get mail: a cancel always tells the attendees, and a delete never does.

The three refuse before an operation starts, every refusal `-32602` but the re-login prompt (`-32603`, for a sign-in without the calendar scope): an invitation mail's event (`imip:<row_id>`) to `event.delete`, an `occurrence` on a server event (an occurrence of the server's series is cancelled by its own id), an account without a backend, an event the cache does not hold and the same call did not just remove (`<account> has no event <id> (cancelled or deleted already, or not synced yet)`), a `scope` other than the two words (`"<word>" is not a scope; use one of occurrence, series`), a `scope` present but blank (`The scope is blank: name it, occurrence or series, or leave it out`), never read as none, an occurrence without a scope (`<summary> is one occurrence of a series: name the scope, occurrence or series`), the `occurrence` scope on a single event (`<summary> is not an occurrence of a series`) or on a series master (`<summary> is a whole series; the occurrence scope names one of its occurrences`), the `series` scope on a single event (`<summary> is not part of a series`) or on an occurrence whose master the series cache lacks (`mp has not read the series of <summary> yet; try again after the next sync`), and an event on a calendar whose `can_edit` is `false`.
The organizer's and the attendee's rules below read the event the change writes to: the occurrence, or the series master.
`event.update` refuses as well a `recurrence` in the `occurrence` scope (`An occurrence repeats by its series' rule; change the rule in the series scope`) and on a single event (`<summary> does not repeat, and mp cannot turn it into a series; create a recurring event instead`), an empty change (`Nothing to change: name at least one field of the event`), a change by an attendee to anything but `reminder` and `show_as`, which the server keeps on the attendee's own copy (`Only the organizer can change this event`), `online_meeting: false` on a Teams meeting (`<summary> stays a Teams meeting: the server keeps its link once it exists`), `online_meeting: true` on a calendar without `online-meeting`, in `event.create`'s sentence, a new `body` on a Teams meeting, whose join details the server would drop, and a field typed wrong.
`event.cancel` refuses as well an event the user does not organize (`Only the organizer can cancel <summary>; decline it instead`) and one without attendees (`<summary> invites nobody, so there is nobody to tell; delete it instead`).
`event.delete` refuses a live meeting: the organizer's with `<summary> is a meeting with attendees; cancel it to tell them`, an attendee's with `<summary> is a meeting you were invited to; decline it to tell the organizer`.
On a CalDAV calendar whose server schedules, `event.delete` also refuses the user's copy of a meeting it organizes that the cache reads as cancelled, or one occurrence of it, with `-32603` (`the CalDAV server tells the attendees of a meeting you organize when it is removed, whatever mp asks, so mp cannot delete it without telling them; cancel it, which tells them`) before anything is written: such a server sends the attendees a cancellation for the organizer's removal whatever the request asks (RFC 6638 3.2.1.3; Zimbra mailed a CANCEL for a `DELETE` carrying `Schedule-Reply: F`, 2026-11-29), and `event.cancel` removes it and says so.

### An invitation mail the account organised

`event.update` and `event.cancel` on an invitation mail's event (`imip:<row_id>`) that is the account's own sent copy of an invitation whose `ORGANIZER` is its own address, the rule the agenda's `is_organizer` follows, send the change by iMIP over the account's SMTP, through the durable outbox, as `send.invite` sent the invitation (PERSO-204).
The sent copy's `invite.ics` is the source of truth: the change keeps its `UID` and goes out at a `SEQUENCE` above every `REQUEST` and `CANCEL` of that `UID` the account holds, and its own sent copy is filed in the store during the send, so the agenda shows it at once.
`event.update` takes `summary`, the time keys, `location`, `body` (the `DESCRIPTION`) and `attendees`, read as on a server event against the agenda's event; it sends the new version (`METHOD:REQUEST`) to the attendees of the new list first and, when the list drops some and the new version can still reach an attendee (one took it, the server deferred it or gave no verdict, or the transport failed with its outbox row left to retry), then a `METHOD:CANCEL` to those, one `SEQUENCE` below the update, marked `X-MAILYPOPPINS-UNINVITE:TRUE`; the organizer's own agenda reads a cancellation it sent with that mark as the uninvitation it is, never as the meeting's end, whatever its `SEQUENCE` and even when it names every attendee of the version the agenda still holds (an update that replaces them all and waits in the outbox), and reads an unmarked one it sent the same way when it names a strict subset of the version's attendees.
It settles `EventUpdateResult` with the new version as the agenda shows it, the id of its sent copy once that is filed, and every recipient either message did not reach yet, each a `RecipientOutcome` with the reason, under what became of it, each list absent when empty.
`refused` holds those it will never reach: the server refused them for good (a 5xx), or the message holds no outbox row a later attempt could use.
`queued` holds those it waits in the outbox for and goes out to on its own with a later sync: the server deferred them (a 4xx), or the transport failed before any recipient took it, its row left `pending_send`.
`parked` holds those whose row the outbox parked in `failed` because the server gave no verdict for a recipient, who may hold it: mp sends it again only on `send.outbox_retry` (`mp outbox retry`), or drops the row on `send.outbox_discard`, which keeps on the agenda the version they may hold.
`event.cancel` sends `METHOD:CANCEL` with `STATUS:CANCELLED` to every attendee, `comment` after the message's first line, and settles `EventCancelResult`, `notified` the addresses that accepted it and `refused`, `queued` and `parked` as on an update; the event stays on the agenda, `cancelled`.
An invitation whose attendees are none but the account itself, as sent or after an update dropped every other one, is cancelled without any mail (PERSO-389): nobody else is there to tell, so nothing goes to the SMTP server; the cancellation's copy is filed in the local Sent mailbox at once and marks the event `cancelled` as a sent one does, through a sync, a daemon restart and a store rebuild; `EventCancelResult` settles with `notified` empty and `nobody_invited: true`, a key absent on every other cancellation.
Where that copy is kept depends on the account: on an IMAP account the outbox APPENDs it to the server's Sent folder, a Gmail or Proton account whose server files its own sent copies included, and a hidden outbox row keeps the local copy until it is there; with `save_to_sent = "never"` no server copy is made and that row keeps the local copy for good; a Graph account cancels no invitation by mail at all, refused before anything is filed.
A client that reads only `refused`, one built before `queued` and `parked` existed, shows a deferred or parked recipient nowhere in the settled change, which then reads as if it reached everyone else; `send.outbox_list` still lists that recipient's row, which is where such a client finds it.
A series is cancelled whole with no scope or the `series` scope (the result names `series`), and one of its occurrences with `occurrence`, its start in the forms of `EventInputParams.start` read in the series' own zone (in the daemon's for a UTC or a floating series), or a bare date for an all-day series, with no scope or the `occurrence` one: the cancellation's `RECURRENCE-ID` is written in the form of the series' `DTSTART`, so it names the identity an override of that occurrence carries, and the series' agenda row lists it among its cancelled occurrences.
An occurrence the account changed on its own (an override, kind `exception`) needs the scope: `occurrence` cancels it, `series` the whole series.
The operation is judged on its first message alone, the update or the cancellation: one that no attendee accepted fails the operation and leaves its outbox row for `send.outbox_list`.
Refused for good by every recipient, it names the addresses and why and sends nothing after it (`No attendee accepted the message: the server refused <address> (<reason>); nothing else was sent, ...`).
Still queued for a later pass, the failure says so (`No attendee has the message yet: the server did not take it for <address> (<reason>); it waits in the outbox and goes out on its own, so do not send the change again; the cancellation to the attendees it drops told <address>; ...`), a recipient the server refused for good named apart, after the outbox clause (`the server refused it for good for <address> (<reason>), who will not get it`), a cancellation the server deferred for some dropped attendees, or the transport failed before any took it, saying it `waits in the outbox for <address> (<reason>)` as well, and one with a recipient the server gave no verdict for says it may have reached them.

Both refuse before an operation starts, every refusal `-32602`: a Graph account (`Changing or cancelling an invitation by mail is not supported for Graph accounts yet (#0036, blocked on #0035)`), an id the agenda does not list (`<account> has no event <id> (an older version of an invitation, or no invitation at all)`), an invitation someone else organised (`<summary> was organised by <address>, not by <account>: only its organizer changes or cancels it, and an invitation you were sent can only be answered (event.respond)`), one that names the account as its organizer but arrived outside its sent mail, which anyone can forge (`<summary> names <account> as its organizer but was received in <mailbox>, not sent from it: ...`), one cancelled already (`<summary> is cancelled already; there is nothing left to change`), one with an earlier change still in the outbox, and a scope that does not fit, in the server's sentences.
An earlier change is still in the outbox when a row of the account carries a `REQUEST` or `CANCEL` of the invitation's `UID` in its iCalendar part and has no final verdict: `pending_send` (never submitted, deferred by the server, or failed by the transport before any recipient took it), `sent_pending_append` (taken by the server, its copy not filed in Sent yet), or `failed` with a recipient the server gave no verdict for; `done` and a `failed` row every recipient refused for good hold nothing back.
The agenda still shows the version before that change and its `SEQUENCE` is not counted yet, so a change built then would reach the old attendees at a sequence the queued one shares or tops; the refusal names the row and the way out (`<summary> has an earlier change waiting in the outbox (row <id>) that has not reached every attendee yet, ...; it goes out on its own with a later sync of <account>, so change <summary> once it has, or drop it first with mp outbox discard -A <account> <id> (a version some attendee may already hold stays on the agenda)`, the parenthesis only when some attendee may hold it; for a row the outbox retries on its own because it never reached the server (PERSO-330) `... the server could not be reached, and the outbox retries it on its own with a later sync of <account> until <minute>, 24 hours after it was queued, so change <summary> once it has gone out, or drop it first with mp outbox discard -A <account> <id> (...)`; for a parked row `... send it again with mp outbox retry -A <account> <id> or drop it with mp outbox discard -A <account> <id> (...), and change <summary> after`, and for a parked row that never reached the server (PERSO-330) `<summary> has an earlier change waiting in the outbox (row <id>): it never reached the server, so nothing was sent, and ...; send it with mp outbox retry -A <account> <id> or drop it with mp outbox discard -A <account> <id>, and change <summary> after`, or, when an earlier pass delivered it to some attendees, `... it reached some attendees and never reached the server for the rest, so ...; send it to the rest with mp outbox retry -A <account> <id> or drop it with mp outbox discard -A <account> <id> (...), and change <summary> after`; for an unfiled copy `... it is filed on its own with a later sync of <account>, so change <summary> once it is, or file it locally at once with mp outbox discard -A <account> <id>, which leaves its copy in Sent to a later sync`); a discard keeps the version as `send.outbox_discard` says, and a discarded row no longer holds a change back.
The check runs again inside the operation, under the account's lock that calendar writes hold, just before the first message is enqueued, so two changes of one invitation sent at once (two clients, or a double submit) never both go out: the second fails with the same sentence and `nothing was sent`, or, when the first already went out and was filed, with `<summary> changed while this change waited to go out, so it was built on the version before; nothing was sent, so change <summary> again as the agenda now shows it`.
`event.update` refuses as well a key an invitation mail cannot carry (`<summary>: an invitation mail carries its summary, time, location, description and attendees, not <keys>`), an empty change, a change of a series or of one of its occurrences (`mp cannot change a repeating invitation yet: <summary> repeats; cancel it, or one occurrence of it, instead`), and an empty attendee list (`An invitation needs at least one attendee; cancel <summary> instead`).
`event.cancel` refuses as well an `occurrence` present but blank, before anything else, rather than reading it as none and cancelling the whole series (`The occurrence is blank: name the occurrence to cancel by its start (2026-12-21T09:00), or leave it out to cancel the whole invitation`), an `occurrence` of an invitation that does not repeat (`<summary> does not repeat, so it has no occurrence to cancel on its own`), the `occurrence` scope on a series with no `occurrence` (`To cancel one occurrence of <summary>, name the occurrence (its start)`), an `occurrence` in the `series` scope, an occurrence before the series starts (`<when> is before the series starts (<start>)`), an instant that is not one of the series' occurrences, the rule expanded from `DTSTART` (`INTERVAL`, `BYDAY`, `UNTIL` and `COUNT` included) with its `RDATE`s and without its `EXDATE`s (`<when> is not an occurrence of <summary>: the nearest are <before> and <after>`, or `the last is`, `the next is`), an occurrence a cancellation the account holds names already (`The occurrence of <summary> on <when> is cancelled already`), a series whose rule mp cannot expand (`mp cannot read the rule of <summary> (<rule>), so it cannot tell which occurrences it has; cancel the whole series instead`), and an occurrence that does not read.

`calendar.rebuild` `{account}` keeps its iMIP meaning, the fold of the stored replies, on every account, since every account's invitation mails feed its view.
On an account with a backend it also drops the account's server cache, keeping the visibility preferences, syncs it afresh and publishes `calendar.changed`, and the settled fold gains `server`: `{calendars, upserts, removed, baselines, failed: [{calendar, error}]}`, or `{error: {code, message, data?}}` when the resync failed, the re-login prompt for a sign-in without the scope.
The fold settles the operation either way, so `mp calendar rebuild` over every account still reports each account's fold.

`message.invite` gained `event_id` on an account with a backend: the server event an invitation mail stands for, read once per mail and remembered, from Graph's `eventMessage` on a Graph account, from the `AssociatedCalendarItemId` of the meeting mail with the row's `Message-ID` on an EWS account, and from the event whose `UID` is the stored invitation's on a CalDAV account (PERSO-257), the occurrence its `RECURRENCE-ID` names for a mail about one occurrence, and the occurrence the resource holds for an invitation to some occurrences only, or `null` when the server names none or the mail has no Graph id, respectively no `Message-ID` or no invitation with a `UID`.
An account without a backend gets no such key.

`calendar_backend = "ews"` reads the calendar of an on-premises Exchange (PERSO-256) through Exchange Web Services, logged in over NTLM with the stored password `[accounts.ews]` `password_from` names; an account with no such password stored is refused with the `mp config set-password` command that stores it.
Its calendars list `write`, `propose-time`, `free-busy` and `server-reminders` and never `online-meeting`, each mailbox of `delegate_calendars` adds a `calendar.list` row named by its address, `can_edit` `false` unless Exchange lets the user create items there, and an event a create made carries its `transaction_id` as on Graph.
A write Exchange cannot hold fails with `-32603` and the backend's sentence: an event in a zone with no Windows name (`Exchange holds an event's time zone by its Windows name, and Antarctica/Troll has none; give the event another zone`), a yearly series with an interval, a Teams link.
A refused EWS login fails the call with `-32603`, the message `EWS login failed: HTTP 401 after the NTLM login as <user>; the server rejected the EWS password; set it with mp config set-password -A <name> <kind>`, the kind being the one `password_from` names and left out when the account uses one password for both (`shared_password`), and `data` `{account}`; it stops the account's calendar sync for the tick, in which no other call asks the server again, and `calendar.rebuild` settles it as `server.error`.
The daemon's login gate holds the refused password as it holds an IMAP one (PERSO-296), on the row of the user and password, which the account's IMAP login shares when it presents the same user and password: a refusal at either holds both, 2 minutes, then 10, then an hour, and a held call answers `EWS login failed: ... (the server refused this password at the IMAP login earlier and is asked again at 10:30, or at once after the password is set again or a sync is started)`.
`account.credentials` lists it as `ews` in `rejected_logins`, and the `calendar:<name>` check of an EWS account is `warn` with `the server rejected the EWS password; set it with mp config set-password -A <name> <kind>` while the gate holds it; a stored password, a `sync.quick` or `sync.full` and a `calendar.rebuild` end the hold.

`calendar_backend = "caldav"` reads the calendar of any CalDAV server (PERSO-257) from the URL `[accounts.caldav]` `url` names (an `https` one, or a plain `http` one on a loopback host, PERSO-348), logged in with HTTP Basic as `username` with the stored password `password_from` names; an account with no such password stored is refused with the `mp config set-password` command that stores it, and one whose table lacks a field with the sentence naming it.
A server whose principal names its calendar home on another host (iCloud's partitions) is refused with `the CalDAV server at <url> keeps the calendars of <user> on <host>, where mp sends the password only when the configuration names that host; set [accounts.caldav] url to <home>`, since the password goes to the configured host only.
Its calendars are the calendar home's collections that hold events, named by their path (`/dav/<address>/Calendar/` on Zimbra), and list `write` and `free-busy`, the latter only when the principal names a schedule outbox (Radicale's names none, PERSO-348), never `propose-time`, `online-meeting` or `server-reminders`: its reminders fire from each event's first `VALARM` and are dismissed and snoozed in mp alone.
An event's id is its resource's path, and an occurrence's that path, `#` and its original start in UTC (`20261222T020000Z`) or as a date for an all-day series; an event a create made carries its `transaction_id` as on Graph.
On a server that advertises `calendar-auto-schedule` the server sends the invitations, updates, cancellations and replies.
On one that does not (Radicale), mp sends them as iMIP mail from the account's SMTP once the write is on the server (PERSO-348): a create or update of a meeting with attendees that the user organizes sends the new version as a `REQUEST` with the resource's `UID` and `SEQUENCE`, and a `CANCEL` to each attendee the update drops; a cancel of the event or of one occurrence sends a `CANCEL`, the occurrence named by a `RECURRENCE-ID` in the form of the master's `DTSTART` and the comment in the message; an answer with `send_response` sends the organizer a `REPLY`.
The mail goes through the durable outbox, and a failed or deferred recipient does not fail the write the server holds: `event.create` settles with `invited` naming who took the invitation and `refused`, `queued` and `parked` naming the others, as `event.update` and `event.cancel` do (`notified` naming who took the cancellation), and `event.respond` settles with `via: "imip"`, `delivered` and, for a reply that did not reach the organizer yet, `refused`, `queued` or `parked`; a retry of a create under the same `transaction_id` finds the invitation's outbox row and sends nothing twice.
An account without an SMTP server is refused such a write with `-32603` before anything is written (`the CalDAV server at <url> does not send invitations, updates, cancellations or replies itself (it advertises no calendar-auto-schedule), and <account> has no SMTP server for mp to send them from; give it one in [accounts.smtp], or make a change that tells nobody`), and `event.respond` with `send_response: false` still records the answer, as an attendee's change to its own copy's reminder or show-as still goes through.
On such a server each tick also brings into the calendar the messages that came by mail: an attendee's `REPLY` sets that attendee's `PARTSTAT` on the organizer's copy, by `UID` and `RECURRENCE-ID`, unless it is older than the copy's `SEQUENCE`, and an organizer's update or `CANCEL` reaches the attendee's copy the calendar holds, each only from a mail whose `From` names one address alone, that attendee, or the organizer the calendar's copy names or the address that copy names as its `SENT-BY` (a `SENT-BY` only the mail names counts for nothing), and never from the Junk or the Trash folder; `calendar.view` shows an invitation mail the account received that is newer than the server's copy (a higher `SEQUENCE`) in place of that copy, while every copy of its event names a `SEQUENCE` and sits in a shown calendar of such a server and the mail passes the same sender rules as a mail brought into the calendar; a hidden calendar keeps its event hidden.
A proposed time fails with `-32603` too, which `features` already rules out.
`event.cancel` with a `comment` on one occurrence the series holds no override for fails with `-32603` before anything is written (`the CalDAV server cannot carry a comment on the cancellation of this one occurrence without first mailing the attendees an update of it, so cancel it without a comment`): the comment rides on the stored copy of the occurrence, and making that copy is a change the server mails as an update before the cancellation.
A refused CalDAV login fails the call with `-32603`, the message `CalDAV login failed: HTTP 401 for <user>; the server rejected the CalDAV password; set it with mp config set-password -A <name> <kind>` and `data` `{account}`, stops the account's calendar sync for the tick, and is held by the login gate on the row of the user and password, which the account's IMAP login shares when it presents the same pair; `account.credentials` lists it as `caldav` in `rejected_logins`, the `calendar:<name>` check of a CalDAV account is `warn` with `the server rejected the CalDAV password; ...` while the gate holds it, and the same three actions as for EWS end the hold.
A 401 whose `WWW-Authenticate` offers no Basic (a server that takes Digest only) is no refused password: the call fails with `-32603` and `the CalDAV server at <host> takes no HTTP Basic login, the only one mp speaks (it offers <schemes>)`, and the gate holds nothing.

The daemon syncs an account's calendar after the mail pass of each of its ticks, under one lock per account it shares with `calendar.rebuild`, `event.create`, `event.update`, `event.cancel`, `event.delete` and `event.respond`, and publishes `calendar.changed` when the sync moved the cache; a sign-in without the calendar scope is skipped quietly there, since the `calendar:<name>` health check already prompts for the re-login.

### The calendar reminders

PERSO-255 has the daemon remind of the server events of every account with a calendar backend; the wire types are `mp_protocol::reminder`.
A reminder falls due at its event's start minus the event's `reminder` minutes, and the daemon fires it at that minute as `calendar.reminder`, once, whichever clients are connected.
A cancelled event, a declined one, one without a reminder and one in a hidden calendar never remind, nor does an invitation mail's event; a reminder that fell due while the daemon was stopped fires once at its start if its event has not ended.
The daemon records what fired, was dismissed or is snoozed per account and event, for the due minute it fired at, so a moved event or a changed setting reminds again at its new minute; the record survives `calendar.rebuild` and a store rebuilt for a new schema version, and an entry goes once its event has ended.

A reminder is `CalendarReminder` `{account, event, summary, start, all_day, location?, online_meeting_url?, minutes_before, presenter, presenter_connection}`: `event` the id `event.get` takes, `start` an RFC 3339 instant in UTC (an all-day event's first midnight in the daemon's zone), and `minutes_before` the event's setting.
The presenter is the one connection that raises the system notification: the most recently bootstrapped desktop app, else the most recently bootstrapped TUI, else none.
`presenter_connection` is that connection's id, the `connection` its `state.bootstrap` answered, and `presenter` its kind, `gui` or `tui`; both are `null` when no desktop app or TUI is bootstrapped.
Every client shows the reminder in its own window, and only the client whose connection `presenter_connection` names notifies, so a reminder raises one notification however many clients are open.

`calendar.reminders` `{accounts?}` -> `{reminders: [CalendarReminder]}` (`CalendarRemindersParams`, `CalendarRemindersResult`) is a query: the reminders that fired and wait, neither dismissed nor snoozed, of every reminding account or of those named, the earliest start first, each with the presenter as it stands at the call.
A reminder whose event stops reminding (cancelled, declined, hidden, its reminder turned off, which is what a dismissal in Outlook reads as at the next sync) leaves the list, and one whose event reminds again without a new firing (its calendar shown again) comes back to it.
The daemon publishes `calendar.reminders_changed` whenever the list changes other than by a firing, which `calendar.reminder` announces itself.

`calendar.dismiss_reminder` `{account, event}` -> `{account, event}` (`ReminderDismissed`) and `calendar.snooze_reminder` `{account, event, minutes}` -> `{account, event, until}` (`ReminderSnoozed`) are commands that affect `reminder:<account>/<event>` and publish `calendar.reminders_changed`, so every client clears or moves the reminder together.
Either may come before the reminder fired: a dismissal ahead of time keeps it from firing, and a snooze makes it fire at `until`, `minutes` (1 to 20160) after the call.
On a backend whose `features` list `server-reminders` the daemon then sends the decision to the server (Graph's `dismissReminder` and `snoozeReminder`), after the answer; a failure is logged and leaves the local record in place.
An event the cache does not hold, one that does not remind, a `minutes` out of range and a snooze of a dismissed reminder are `-32602`.

### Long-running operations

A method whose kind is *operation* answers at once with `{"operation_id": str}` and does the work in the background.
An answer may carry members beside the id when the method knows something before the work starts: `send.draft` answers `{operation_id, held: true}` when it armed a hold, and `message.list_stream` answers `{operation_id, account, mailbox, total}`, the head of the listing it is about to stream.
A client reads `operation_id` from every operation answer and the other members only from the methods that document them.
The id is an opaque non-empty string, unique for the life of the daemon process: a client echoes it and never parses it.

An operation is in one of five states, `queued`, `running`, `succeeded`, `failed` or `cancelled`, and it moves forward only: `queued -> running -> {succeeded, failed, cancelled}`, plus `queued -> {succeeded, failed, cancelled}` for work that finishes before it reports anything.
The last three are terminal, and a transition out of a terminal state is a silent no-op: the loser of the race is a worker that was already told to stop, and neither a crash nor a second finished event is an answer to that.
A progress report on a queued operation moves it to `running`, because a report is evidence of running.

An operation is daemon-wide rather than connection-private: any initialized connection may read any live id, and its events reach every bootstrapped connection.
The daemon serves one user's data directory, and a GUI that started a sync must be watchable from the CLI window beside it.

`operation.status` takes `{"operation_id": str}` and returns:

```json
{
  "operation_id": "8f2c…",
  "method": "sync.quick",
  "state": "running",
  "scope": "durable",
  "progress": {"phase": "body", "done": 42, "total": 214, "message": null},
  "result": null,
  "error": null
}
```

Every member is present, and the three that have nothing to say are `null`.
`method` is the method that started the operation and `scope` its declared `cancel_scope`.
The newest report survives the finish, so a client that missed the last progress event can still read it.
`result` is what a succeeded operation produced, `error` the `{code, message, data}` object a failed or cancelled one carries, and never both.
The same object is one entry of the bootstrap snapshot's `operations` array, which lists every operation this daemon has not settled, in start order.

`operation.cancel` takes `{"operation_id": str}` and returns `{"operation_id": str, "state": "cancelled"}`.
It is synchronous and terminal at once: it shuts the operation's token, settles the state and publishes the finished event before it answers, so the `operation.status` a client calls immediately afterwards already says `cancelled`.
The worker observes its token whenever it next looks, and its later result is the ignored invalid transition above.
The answer is therefore a fact and not a promise.

Where a worker looks is part of its method's contract, and a method whose work ends in a write looks immediately before that write, its commit point.
`contact.rebuild` looks every 256 rows of its walk and once more before the contacts cache write; `calendar.rsvp` and `send.invite` look once the reply or the invitation is built, before the durable submission; `event.respond` looks once the account's calendar backend is connected, before it sends the answer to the server, and on an invitation mail's event where `calendar.rsvp` does; `event.create` looks once the backend is connected, before it posts the event, and `event.update`, `event.cancel` and `event.delete` before they send the change; `calendar.freebusy`, which writes nothing, looks once the backend is connected and abandons the server call when its token shuts.
A cancel that lands before the commit point drops what was prepared: the cache stays as it was, nothing is submitted and no outbox row is minted.
A cancel that lands after it cannot recall the write or the submission, which then completes under an operation that already reads `cancelled`.
A client therefore words a cancelled end of these methods as having stopped waiting rather than undone.

`sync.quick` and `sync.full` look before the fetch, before each mailbox, and on an IMAP pass between two batches of one mailbox's bodies.
An IMAP pass downloads and ingests one mailbox at a time, a batch of at most 20 messages at a time, each batch ingested before the next is downloaded (PERSO-300), so a cancel waits for one batch at most.
A cancel that lands before a mailbox leaves it untouched; one that lands inside a mailbox closes it once the batch in hand is ingested, with the rows written so far, its flags and its cursor, the way a pass cut by its body deadline is closed, and nothing after it is touched.
The mailboxes already ingested stay written, since a pass is idempotent and the next one resumes from their cursors; a Graph pass fetches and ingests one mailbox at a time and looks only before each.
The prune pass never runs after a cancel, and the outbox and mutation drains at either end of the pass are not stopped.
A cancelled pass publishes no `sync.completed` and leaves the account's `sync_health` as it was.
It does announce the mailboxes it kept: one `state.invalidate` of `mailbox:<account>/<slug>` with scope `{"query": "counts"}` per mailbox whose counts it moved, before its worker returns, so another client re-reads them without waiting for the next tick; a cancelled dry run announces nothing.
A pass that is waiting for an account tick already running, the scheduler's, the watcher's or another client's, or has joined one, and is cancelled stops that tick too, at its next stop point (PERSO-321): the user asked for the sync of the account to stop, whoever started it, and the scheduler and the watcher tick again later.
The exceptions are a `sync.full` waiting for a quick tick and a `sync.quick` waiting out a follow-up bounded below its own `limit`: neither joins the tick it waits for, so its cancel ends only its own wait, it settles `cancelled` having run nothing, and the tick runs to its end.
A tick a cancel stopped, its runner's or a joiner's, publishes no `sync.completed`, owes no backlog, and is a cancelled sync for every pass awaiting it: a `sync.quick` or `sync.full` that ran it or joined it settles `cancelled` with `operation_cancelled`, even when that pass's own client did not cancel it, and a pass that was waiting for it runs no follow-up.
The pass of an account whose one server is its calendar's (PERSO-318) is its calendar sync alone, which has no point to stop at: its cancel settles it `cancelled` and the client stops waiting, while the calendar sync finishes in the daemon and publishes the `calendar.changed` it earns; `mp sync`, the TUI and the desktop app say so (`mp_client::format::calendar_sync_cancelled_line`, and the desktop's `calendarSyncCancelledText` from `account.list`'s `calendar_only`).

Cancelling an operation that has already finished is `-32602` with `data` of `{operation_id, state}`, naming the state that made the cancel impossible, and both `operation.cancel` and `operation.status` refuse an id the daemon never issued with `-32602` and `data` of `{operation_id}`.

**A settled operation is remembered for the next 256 operations and then forgotten**, and an id past that window answers exactly as one this daemon never issued.
The window exists because the table used to hold every operation the process had ever run, which the P6-U9 soak measured at about 0.8 KiB each and a daemon that syncs every five minutes turns into tens of megabytes a year ([baselines/phase6-soak.md](baselines/phase6-soak.md)).
No client is affected by it in practice: `operation.status` is polled while an operation runs and for a moment after it finishes, never about one that finished a thousand operations ago, and a client that outlived a daemon restart already has to handle an id the daemon does not know.
`-32008` `operation_cancelled` is not used for either: it is the operation's own answer to its caller, and one code may not mean two things on one connection.

Progress travels as the lifecycle event kind `operation.progress`, with a payload of `{operation_id, phase, done, total, message}`, where `total` and `message` are `null` rather than absent when there is nothing to say: a client reads `total` to draw a bar and has to tell "unknown" from "missing field", and `outcome` is the one member that is absent unless a report settles one send (below).
Every report is its own event and none coalesce, so `done` never skips a step.

`send.approved` reports each draft of its batch twice: phase `draft`, `done` the draft's index and `message` its selector, before the draft is sent, and phase `draft_done`, `done` one more, `message` null and `outcome` the draft's `SendOutcome`, the element the batch's `ApprovedOutcome.results` will hold for it, once it settled, a failure included (PERSO-223).
`outcome` is a member of `mp_protocol::operation::Progress` that is absent from every other report, so no other operation's progress moved a byte.
The daemon sends the data and no wording: a client renders the line from `outcome` with the formatter it renders the settled answer with (`mp_client::format::send_approved_line` for `mp draft send-approved`), so a daemon and a client of two versions cannot print one batch in two wordings, and keeps the settled `ApprovedOutcome` for the counts.
A daemon that predates `draft_done` sends only the first report, and a client then renders every line from the settled answer.
The fixtures are `send.approved.{request,response}.json` and `notification.operation_progress_draft_done.json`.

The terminal transition travels as `operation.finished`, with a payload of `{operation_id, state, result}` for a success and `{operation_id, state, error}` for a failure or a cancellation.
The absent member is absent rather than null.
A cancelled operation's error is the table's own `-32008` with `{operation_id}`, so a client that missed the `operation.cancel` response learns the same fact from the event.
Starting an operation and moving it to `running` publish nothing: a client learns that an operation exists from the answer that carried its id.

Both kinds are lifecycle events, so they survive a queue overflow and a poisoned queue: no snapshot brings a progress report back.
They take an ordinary state revision, from the same counter every committed change takes one from, so a client compares them against its watermark like any other event.

When a connection closes, the daemon cancels the non-terminal operations that connection started **and** declared `client_scoped`, in start order.
Its durable operations keep running, another connection's work of either scope is untouched, and its own finished operations are left alone.
A cancellation from a disconnect is indistinguishable from an explicit `operation.cancel`: same state, same finished event, same `-32008` inside it.
A second code for "your socket went away" would be a distinction only the daemon can see.

## Error codes

JSON-RPC's own codes keep their meanings: `-32700` parse error, `-32600` invalid request, `-32601` method not found, `-32602` invalid params, and `-32603` internal error.
The daemon's conditions occupy `-32010` to `-32000`.

| code | name | `data` |
|---:|---|---|
| -32000 | `not_initialized` | `{}` |
| -32001 | `identity_mismatch` | `{daemon: {data_dir, config_dir}, client: {data_dir, config_dir}}` |
| -32002 | `protocol_incompatible` | `{daemon: {version, min, max}, client: {min, max}}` |
| -32003 | `capability_missing` | `{missing: [..], daemon: {version, min, max}}` |
| -32004 | `frame_too_large` | `{limit, seen, fallback?}` |
| -32005 | `account_unknown` | `{account}` |
| -32006 | `account_not_ready` | `{account, state}` |
| -32007 | `config_invalid` | `{path, line?, message}` |
| -32008 | `operation_cancelled` | `{operation_id}` |
| -32009 | `shutting_down` | `{}` |
| -32010 | `draft_invalid` | `{account, id, path, diagnostics: [{line, message}]}` |

`identity_mismatch` names both directories on both sides so the client can print all four and tell the user which override to drop.

The two version refusals name the daemon's application `version` and protocol range, because a refused client never reads the handshake result that would otherwise tell it which daemon it reached.
A daemon of 0.12.0 or older sends `daemon: {min, max}` without `version` in `protocol_incompatible` and no `daemon` in `capability_missing`, so a client treats the field as optional.
`frame_too_large` reports the cap that was breached and the byte count that breached it, the same pair the decoder produces.
`message.html` answers it for a rendition over its own 8 MiB inline limit, with `fallback` naming the method that serves the same bytes as a file.
It can also arrive inside an `operation.finished` event as a failed operation's `error`: a `message.list_stream` row too large for any frame fails the stream that way, with the same `{limit, seen}` and no `fallback`.
`message` is a human-readable line for the log and the CLI, and clients match on the code, never on the message text.

`draft_invalid` is its own code rather than an overloaded `-32602`, because "you asked for a draft that does not exist" and "the draft you asked for will not parse" may not be the same answer on one connection, and its `data` is the `draft.invalid` payload, so a client renders the caller's refusal and the watcher's event with one piece of code.

The read-only methods use four of these, and `mailbox.list` uses the same two account refusals `message.list` does.
An account no configuration names is `account_unknown`, carrying the name that was asked for; a configured account with no readable store is `account_not_ready`, carrying the same `state` `account.list` reports for it, so two answers about one account cannot contradict each other.
The daemon answers before it has opened any account's store (PERSO-109), and an account whose store its runtime is still opening is `account_not_ready` with `state: "opening"` from every method that would read or write the store, `sync.*`, `send.*`, `message.search_server`, `hook.list` and `contact.rebuild` included, rather than a second open running a second integrity check of the file; `account.list` reports it `opening` too.
That refusal is transient: the account's `account.state_changed` to `ready` follows once its store is open, after a `mailbox.counts_changed` invalidation for every row its catalogue added to the configured hierarchy, so a client waits and asks again, or shows the account opening, rather than failing the user's command.
`mp_client::opening_account` reads it and `Connection::call_awaiting_open` is the waiting call.
A mailbox the account does not have is `-32602` naming the ones it does, because the caller asked for something that does not exist rather than for something the daemon refuses.
A store that exists and then fails to open or to read is `-32603`.
The message and mailbox reads, `calendar.list`, `calendar.view`, `calendar.reminders`, `event.get`, `note.list`, `note.get`, `note.export` and `send.outbox_list` read through the account's pool of read connections once its runtime is up, and a pool whose connections all stayed checked out past their wait is that `-32603`.
The three note reads are the exception: `note.list`, `note.get` and `note.export` answer as usual, and each note of such an account keeps the selector it was set under and is not marked orphaned, as for a store that cannot be read.

The CLI maps two of these onto stable exit codes: `3` for an incompatible daemon, which prints the `mp daemon restart` command, or says to install the matching `mp` when the daemon's lowest protocol is above this build's highest (`VersionRefusal::client_is_older`), and `4` for a daemon that is unavailable or failed to start, which prints the socket path, the daemon log path and the `mp daemon run` command.
Exit 4 is also what a client reaches after an on-demand start it asked for did not produce a daemon within its bound; the start policy and its bound are in [daemon-operations.md](daemon-operations.md#on-demand-start-and-the-no-daemon-list).

## Event semantics

State changes reach clients as the `state.event` notification, whose `params` is an event envelope of `{instance_id, revision, kind, payload}`.

`instance_id` is the daemon instance that produced the event, and a client that sees an unfamiliar instance has been reconnected to a new daemon and must bootstrap again.
`revision` is the monotonic state revision the event moves the client to, and `0` is the pre-bootstrap sentinel that never appears on the wire.
`kind` selects the client's handler, for example `account.state_changed`.
`payload` is an object so a kind can gain fields without a version bump.

The revision counter is dense: it is strictly increasing within an instance and every committed change takes the next number, so no number is ever skipped on the daemon's side.
What one connection receives is strictly increasing but not necessarily dense, because coalescing merges two queued events into one that carries the newer revision and the older number never travels.
A merge never crosses a lifecycle event queued between the two (PERSO-337), so a change committed before a lifecycle event is delivered before it: the account states of a configuration swap reach a client ahead of the `config.changed` that closes it.
Delivery order is therefore the contract, and the daemon says so itself when something was lost: a `state.resync_required` notification, never a hole a client has to infer.

A client compares each event against its watermark and does one of four things: an event above it is applied and moves it; one at or below it is a duplicate the snapshot already carries and is dropped without a word; one from an unfamiliar instance is refused whatever its number, because revisions are only comparable within the daemon process that issued them; and a `state.resync_required` poisons the stream until a fresh `state.bootstrap` clears it.
An instance change poisons it the same way: a client that kept applying past either would build a state nothing on the daemon's side corresponds to.

`mp-client`'s `StateTracker` implements exactly these four rules, and the TUI watermarks through it.
It applies any revision above the watermark however far above, because a coalesced stream skips numbers and a skipped number is not a loss; the only gap it acts on is the one the daemon announces with `state.resync_required`.

### Event kinds

An event either replaces a small resource whole or names one whose cached answer went stale, and the kind says which.

`account.state_changed` is the kind an account's readiness travels as, with a payload of `{account, state}` where `state` is the `opening`/`ready`/`blocked` the snapshot uses, plus a `reason` when it is `blocked`.
It is what converges a snapshot taken while an account was still `opening`, and it needs no second bootstrap.
`draft.changed` replaces one draft whole, with a payload of `{account, id, path, to, subject, status, valid, ready, server?, version?}`, the snapshot row plus its account and the file's content version.
`version` is the hex SHA-256 of the file's bytes as the watcher read them: a mirror state that moved (a push that landed) describes the draft again with the version the last event carried, so a client that shows the file reads it again only when `version` moved, and treats an event without one, from an older daemon, as a write (PERSO-272).
`draft.invalid` replaces the *same* resource, `draft:<account>/<id>`, with a payload of `{account, id, path, diagnostics}`, where a diagnostic is `{line, message}` and `line` is 1-based, file-relative and `null` for a refusal by value rather than by syntax.
A syntax `message` is the reason without its position: the YAML parser's own for a block that does not load, and `the key "<key>" is written more than once` for a key written twice, whose `line` is that of its second copy.
A `-32010` refusal's `message` is its first diagnostic, as `line <n>: <message>` when the diagnostic has a line.
It is a replacement rather than a lifecycle event because a broken draft is a fact about a resource that stays true until somebody fixes the file: it reduces into the snapshot, so a client that connects after the breakage still learns about it, and fixing the file replaces the row rather than adding a second one.
All three are replacements because they are small and a client that re-queried them would learn nothing the payload did not already carry.

`signature.changed` says that a signature file was written, with a payload of `{name, path}` where `name` is the file stem.
It is a lifecycle event and reduces into no snapshot: signatures are global rather than per-account, so no per-account change can carry one, and the event is a "re-read the list" for a client that caches signature bodies.
`signature.removed` says that a signature file the watcher had announced is gone, deleted or renamed away, with a payload of `{name}`; a rename publishes it for the old name and `signature.changed` for the new one. It is a lifecycle event too, `mp_protocol::events::SignatureRemoved`.

`contact.changed` says that an account's contact index was written, with a payload of `{account, contacts}`, the count the index holds now (`mp_protocol::events::ContactChanged`): a `contact.rebuild` the cache guard let through, the build a `contact.search` or `contact.stats` ran because the account had no current index, and the bump a sync (the runtime's tick included) or a send gives the addresses it saw, a send being any message the outbox delivered: `send.draft`, `send.approved`, `send.invite`, `send.outbox_retry`, `calendar.rsvp` and `event.respond` announce it as they finish, and a send the outbox resumed or drained on its own is counted, and announced, by the next sync's bump. It is a lifecycle event, and a client showing the contacts reads them again with `contact.search`.

`calendar.changed` says that an account's calendars or events moved, with a payload of `{account}` (`mp_protocol::calendar::CalendarChanged`): a calendar sync that changed the cache (a tick's, a `calendar.rebuild`'s, or the one after an `event.respond`, an `event.create`, an `event.update`, an `event.cancel` or an `event.delete`), an answer to an invitation, a new, changed, cancelled or deleted event, or a `calendar.set_visibility`. It is a lifecycle event, and a client showing the calendar reads it again with `calendar.list` and `calendar.view`.

`sender.blocklist_changed` says that the blocked senders changed, with a payload of `{entries}`, the whole sorted list (`mp_protocol::sender::BlockedSenders`), published by a `sender.block` that added an entry and a `sender.unblock` that removed one. It is a lifecycle event, and a client showing the list replaces it with the payload.

`note.changed` says that the notes on mail changed, with a payload of `{notes}`, every note newest first with `selector` and `orphaned` decided (`mp_protocol::note::NoteListing`), published by every `note.*` call that wrote the notes file (PERSO-315). It is a lifecycle event: a client showing the notes list replaces it with the payload, and one showing rows sets each row's note glyph from the note whose `account` and `message_id` (or `draft_id`) match the row, never by selector, so every copy of the message and both UID-qualified twin rows take it.

`calendar.reminder` says that a reminder fell due, with a `CalendarReminder` as its payload ([The calendar reminders](#the-calendar-reminders)); `calendar.reminders_changed` `{account}` (`CalendarRemindersChanged`) says that one was dismissed, snoozed or left the list, and a client showing reminders reads `calendar.reminders` again. Both are lifecycle events.

`mail.arrived` says that a tick brought an account new mail worth a system notification, with a payload of `{account, arrivals, presenter, presenter_connection}` (`mp_protocol::events::MailArrived`), `arrivals` being `[{from, subject}]` and never empty (PERSO-186).
It is published once per such tick, after the account's post-tick judges, the blocked senders and the mail hooks, are done with it, and it lists the messages that are still unread in the Inbox, from neither a blocked sender nor the account's own address, and above what the account held before the tick, so a first sync, a backlog drain or a renumbered mailbox announces nothing.
A message that was above it at the tick that first failed to write it is listed by the tick that writes it (PERSO-335).
The presenter is elected as a reminder's is, and only the client on `presenter_connection` raises the notification ([The calendar reminders](#the-calendar-reminders)). It is a lifecycle event.

`message.body_fetched` `{account, row_id}` says that the daemon's fetch of a row's evicted body is over, stored or failed (PERSO-205): a client showing that row's `body_pending` sentence reads `message.get` again. It is a lifecycle event, since no snapshot carries a fetch.

`message.server_hit` carries one hit of a live `message.search_server`, with a payload of `{operation_id, hit}`.
It is a lifecycle event: a hit is a fact about a moment in one search, two hits never merge, and no snapshot brings one back, exactly as an `operation.progress` report does not.

`state.invalidate` says that a cached query went stale, with a payload of `{resource, scope}`: `resource` is what to re-read, as the `family:path` a method's `affected` list uses, and `scope` is the identity of the query whose answer is now wrong.
Mailbox and outbox counts travel this way, as `{"query": "counts"}` over `mailbox:<account>/<slug>` and `outbox:<account>`, because that is what makes them coalescible: a hundred count changes for one mailbox are one thing to re-read.
A mailbox's listing travels as `{"query": "list"}` over `mailbox:<account>/<slug>`: `message.move`, `message.archive`, `sender.block` and the blocked-senders runner publish it for the mailbox their rows went into, since a client cannot add a row it was never sent (PERSO-286).

`state.remove` says that a resource is gone, with a payload of `{resource}`.
A row that left its mailbox through `message.move`, `message.archive`, `message.delete`, `sender.block` or the blocked-senders runner travels as `state.remove` of `message:<account>/<mailbox>/<uid>`, named by the mailbox and the uid it had there, so every client drops it from a held listing and from its search hits whichever client or daemon task moved it (PERSO-286); a settled op the server refused announces no `state.remove`, since its rollback put the row back (its `list.patch` is a `reset`, below).
A removal is a fact about a moment and is never merged with anything, in either direction, including another removal of the same resource.

`list.patch` says which rows of one mailbox a user action, a sync or the blocked-senders runner changed, with a payload of `{account, mailbox, total, ops}` (`mp_protocol::listing::ListPatch`), for a client holding windows of `message.list_window`.
It describes the flat rows of a mailbox only; a window of conversations, and a per-conversation summary, are not patched by it.
`mailbox` is the mailbox's store key, as a window answer echoes it.
`total` is required, and is how many messages the whole mailbox holds after the change, the `total` of an unfiltered window answer.
A client holding a filtered window, or a `message.search` result, keeps its own count of the rows it lists: the patch's `total` is not that size; a filtered window's `filtered_total` moves by the inserts and removes of rows the filter keeps.
A row in a patch carries its `key` as a window row does, and the client joins it with the `selector_prefix` of its own window answer of that mailbox; a move, a delete or a block that adds or removes a copy of the same message in a mailbox sends an `update` of the other copy, whose `key` changed with it.
`ops` is a list applied in order, each an object tagged by `op` (`ListPatchOp`):

- `{"op": "insert", "row": ListRow}` is a row that joined the mailbox, a whole window row with its `ord`; a client holding the gap that `ord` falls in places it there, and one holding the row already treats it as an update.
- `{"op": "update", "row": ListRow}` is a row that changed in place, sent whole; a client replaces the row with the same `id`, and one not holding it does nothing.
- `{"op": "remove", "id": i64, "ord": [i64, i64]}` is a row that left the mailbox: `id` names the row a client holds, and `ord` is the place it had, for a client that holds the gap but not the row (a removal above its window shifts its `position`); a client not holding it does nothing.
- `{"op": "reset"}`, alone in `ops`, says the change was too large to list: a client reads its windows of the mailbox again. It is sent when the ops would pass 200 rows (`mp_protocol::listing::LIST_PATCH_MAX_OPS`) or 65,536 bytes of serialised ops (`LIST_PATCH_MAX_BYTES`).

An op whose `op` a client does not know, from a later daemon, is applied as a `reset`, and the client still applies the ops around it: one new kind of op never makes it refuse the whole patch. `mp_protocol` decodes such an op as `ListPatchOp::Unknown` and the desktop app's `listPatchOf` as `{"op": "unknown"}`; the daemon never sends one.

The daemon publishes it after the store committed the change and after the action's `state.remove` events and its `state.invalidate` of the destination's listing; the counts' `state.invalidate` may come before or after it, and so may the call's answer.
One publisher per account takes the actions one after the other and reads each row when it publishes the patch, so the rows of a later patch never hold an older state than an earlier patch's.
A client that ignores the kind hears exactly what it heard before: `message.set_read` and `message.set_flag` publish an `update` in the row's mailbox, `message.delete` a `remove`, `message.move` and `message.archive` a `remove` patch for the source mailbox then an `insert` patch for the destination, and `sender.block` the same pair per account for the Inbox rows it moved to Junk; an undo is the inverse call and publishes as one.
A row that a later call moved on before the patch was read is still removed from the mailbox the first call took it out of, and inserted only where it is now.
A call refused before the commit publishes no patch, since the row is where it was, and neither does a flag write that leaves the row's flags as they were.
A settle the server refused publishes a `reset` of the row's mailbox and of a move's destination: a window read while the server held the op holds the row where the undo no longer has it.
A refused settle that also undid later ops on the message, and a drain or a sync pass that rolled back ops the server refused, publish a `reset` of every mailbox with a total, since the undo puts back rows that earlier patches moved and the queue does not report which.
A sync pass publishes what it committed as one batch, one patch per mailbox: an `insert` of each row it ingested, an `update` of each row it rewrote in place (the server's flags, a rebound UID, the attachment flag or the addresses its repair of an older build's rows stored again from the raw message), a `remove` of each row it pruned, with the `ord` the row had, and a `reset` of a mailbox where a UIDVALIDITY reset unbound rows or where the pass named more than 200 rows, whose rows are then not read.
`message.fetch` and the restore of a delete the server refused publish an `insert` of the row they landed, or an `update` when the ingest rewrote a row the store held, and the blocked-senders runner publishes its moves into Junk as `sender.block` does.
A pass that fetches a stored row again unchanged publishes nothing for it, so a message delivered to the Inbox is one `insert`, and the stored row an ingest unbinds from a UID another copy of its message now holds is an `update`, since its `key` changes when a twin shares its mailbox.
A copy the daemon files in Sent itself, the sent copy of a send among them, publishes an `insert`, and the answered or forwarded flag a send sets on the message it answers an `update` of each copy whose flags changed; the attachment flag a Graph pass repairs from the server's attachments, or from the inline parts it classifies, is an `update` of the row whose flag changed.
A folder rename that moved rows to the new name's mailbox, or dropped the ones it held already, publishes a `reset` of the old and the new name's mailbox, and the rebuild of a store file the daemon cannot use a `reset` of every mailbox the old file held, before the copies the rebuild files in Sent again are inserted.
Outside the flat list and its patches: a note travels as `note.changed`, a draft and the Drafts mailbox as `draft.changed`, each with a `conversation.patch` of the conversations it marks (below), and a write to the store by another process is no change the daemon makes and publishes nothing; no supported program but the daemon writes the store (the `mp` CLI is a client of the daemon), and one daemon serves a data directory.
A store file too damaged for the rebuild to read which mailboxes it held publishes no `reset` of them.
A change whose publisher fails to start, or whose store the publisher then cannot open or read, publishes a `reset` of each mailbox it named, or of every mailbox the account lists when it named none, with the `total` the mailbox counts last carried.
A window client applies a patch whose `revision` is above its window's `as_of` and drops one at or below it, as for every event, except the first patch above an `unsettled` window's `as_of`, at which it reads the window again ([The windowed listing](#the-windowed-listing)).
It is a domain event: an overflow discards it and the re-bootstrap the client is asked for reads its windows again. Two patches are never merged, since each is an edit applied in order.
A client with no window ignores the kind, and so does a client that cannot skip the read it would replace.
The daemon offers the capability `list.patch.complete`, its promise that every change it makes to a flat list publishes a `list.patch`, with the exceptions just named, and a client asks for it as optional at the handshake and reads it back from `state.bootstrap`.
The TUI asks for it; the desktop app does not yet, and reads the list again on every `state.invalidate` of it.
With it, the TUI folds each patch of its open mailbox into the flat list it read whole and reads it again only on a `reset`, an unknown op, a patch whose result disagrees with `total` or holds a row it cannot place, an overflow re-bootstrap and a rolled back mutation.

`conversation.patch` says which conversations of one mailbox a change altered, with a payload of `{account, mailbox, ops}` (`mp_protocol::listing::ConversationPatch`), for a client holding the conversation list of `message.list_conversations`.
It is its own kind beside `list.patch`, published after the `list.patch`es of the same change, so a client holding flat rows skips it by kind and a client holding conversations needs no flat row to rebuild one.
`mailbox` is the mailbox id as `message.list_conversations` takes it.
A conversation row carries `ord`, `[date_sort, id]` of its newest member's stamp across every mailbox and of its `latest` row: the listing is sorted by it, descending, and a listing answer carries it on every row too.
`ops` is a list applied in order, each an object tagged by `op` (`ConversationPatchOp`):

- `{"op": "set", "thread_id": string, "rows": [ConversationRow]}` is the conversation keyed `thread_id` as the mailbox lists it now, whole: a client drops every row it holds whose `thread_id` is that key and places each of `rows` by its `ord`. It is nearly always one row; it is more when copies of one message without a thread, or such a copy and a thread named after its `Message-ID`, share the key, which is why a `set` replaces by key rather than by row.
- `{"op": "remove", "thread_id": string}` says the mailbox lists no conversation under that key any longer: its last member left the mailbox, or the members joined another conversation. A client drops every row with that `thread_id`, and one not holding any does nothing.
- `{"op": "reset"}`, alone in `ops`, says the change was too large to list: a client reads the mailbox's conversations again. It is sent past 200 conversations or 65,536 bytes of serialised ops, the limits of a `list.patch`.

An op a client does not know is applied as a `reset`, and the client still applies the ops around it, as for `list.patch`; `mp_protocol` decodes it as `ConversationPatchOp::Unknown`.
A client that applies every patch to a list it read whole ends with the rows and the order a fresh `message.list_conversations` of the mailbox answers, since the daemon reads each published row with the fold that listing runs, restricted to the touched conversations.

A conversation's row in one mailbox counts its members in every mailbox (`count`, `mailboxes`, `participants`, `has_attachments`, the date and `ord` of its newest member), so a change to one member alters the row in each mailbox that holds a member.
For each row a change names, the daemon reads the conversation the row is in now and, when the row left one (a delete, a prune, a re-thread), the one it left, and publishes them to the mailbox the row was in, the mailbox it is in now and every mailbox that holds a member of either conversation now.
A mailbox where a conversation has no member left gets a `remove` of it.
A change that resets a flat list (a UIDVALIDITY reset, a pass naming more than 200 rows, a rollback the queue does not detail) or that deleted a row whose conversation it did not record publishes a `reset` to every mailbox the account holds rows in.

The changes that publish it are those that publish a `list.patch` (a read or flag change, a move, an archive, a delete, a block and the blocked-senders runner, an undo, a fetch, a restored delete, a sync pass's inserts, reflags, rewrites and prunes, a send's Sent copy and the flag it sets on the source, a Graph pass's attachment repair, a folder rename and a store rebuild), plus three changes that alter no flat row: the re-threading a sync's ingest does when a reply or the parent of earlier mail joins rows into another conversation, and the merge of conversations a Gmail or Graph pass makes from the server's thread ids, each a `set` or `remove` of the conversation a moved row left and a `set` of the one it joined; a note set, changed, done, handed off, cleared or synced from another machine, a `set` of the conversations holding each message whose note state changed; and a refresh of the drafts index that changes which messages an unsent draft answers or forwards (a reply or forward written, sent, discarded, deleted or approved, read again by `draft.list` or the mailbox counts), a `set` of the conversations holding each message that gained or lost a draft, which is what `has_draft` reads.
The patches of a note and of a draft are queued before the call's `note.changed` or `draft.changed` and published after it by the account's publisher, like every patch; a draft file a program writes outside the daemon changes no conversation row until a refresh of the index reads it, and that refresh publishes the patch.
A flag write that leaves the flags as they were, and a call that is refused, publish none.
A change whose publisher fails to start, or whose store the publisher then cannot open or read, publishes a `reset` of each mailbox it named, or of every mailbox the account lists when it named none, as for `list.patch`.
The writes the flat list's exceptions name publish none: a write to the store by another process, and a store file too damaged for the rebuild to read which mailboxes it held.
It is a domain event: an overflow discards it and the re-bootstrap reads the conversations again. Two patches are never merged.
A client with no conversation list ignores the kind, and so does a client that cannot skip the read it would replace.
The daemon offers the capability `conversation.patch.complete`, its promise that every change it makes to a conversation list publishes a `conversation.patch`, with the exceptions just named, and a client asks for it as optional at the handshake and reads it back from `state.bootstrap`; with it, a client holding conversations needs to read them again neither on a `state.invalidate` of the mailbox's listing nor on a `draft.changed` or a `note.changed`.
The TUI asks for it.
With it, the TUI folds each patch of its open mailbox into the conversation list it read whole, reads the members of an expanded conversation that a `set` replaced, and reads the list again only on a `reset`, an unknown op, an overflow re-bootstrap and a rolled back mutation; it still reads the list again on a `draft.changed` and on a note in conversation mode.
The desktop app's webview folds the patches when its bootstrap names the capability, but the desktop shell does not ask for it yet, so the app still reads its conversations again on every `state.invalidate` of them.

`send.hold_started`, `send.hold_tick`, `send.hold_fired` and `send.hold_cancelled` are the four kinds of the undo-send hold, described below.

`daemon.shutting_down` says that this daemon has accepted a stop and is going away, with a payload of `{grace_secs, pending}`, the same two members `daemon.stop` answered with.
It is a lifecycle event, it reaches every bootstrapped connection once, and it is the last thing a client is told before its socket closes; the shutdown sequence above says where in that sequence it is published.
A client renders it and waits for the EOF: reconnecting is what it already does when a daemon goes away, and this is the second of warning that distinguishes an orderly stop from a crash.

`diagnostic.check_changed` says that one of the daemon's health checks moved, with a payload of `{name, status, detail}`, the same three keys `snapshot.diagnostics` and `diagnostic.health` carry.
It is a lifecycle event, published when the `status` changes or when the `detail` changes under a `warn` or `fail` (a second ignored key while `config_loaded` already warns), and never for a check that did not move or for a new detail under `ok`: a daemon that republished its whole check set on every evaluation would fill a client's activity log with news that nothing happened.
A name a client has not seen before was `ok` as far as the daemon is concerned, so the first evaluation after a startup announces what is wrong and says nothing about what is right.

`operation.progress` and `operation.finished` are the two lifecycle kinds of the operation family, described with the long-running operations above.
`sync.completed` is the third lifecycle kind, described below.

`mutations.rolled_back` says that a drain of the mutation queue that ran outside a sync tick rolled queued mutations back, with a payload of `{account, failed}`, `failed` being the count that the drain rolled back (#0133).
A `settle: true` move the server refuses publishes it too, counting the later ops on the same message that its rollback undid unrun (a star a `settle: false` client queued behind it): the command's error tells only its own caller, and those ops belong to another client (PERSO-243).
It is the drain's counterpart of a tick's `failed_mutations`, published only when `failed` is above zero, and a client answers it the way it answers that count: a warning and a re-read of the account's rows, which is where the rolled-back rows come back.
It is its own kind rather than a `sync.completed` with every counter at zero, because a `sync.completed` moves the `last_sync` ledger behind `sync_health` and a drain ran no sync: an account whose sync is failing would read as synced.
It is the fourth lifecycle kind, reduces into no snapshot, and merges with nothing, since two rollbacks are two counts.
`config.changed` and `config.invalid` are the fifth and sixth: `config.changed` carries `{added, updated, removed, config_revision}` and closes every successful swap, `config.invalid` carries `{path, line, message}` and is the diagnostic a rejected candidate publishes.
Both are lifecycle events, so two swaps never coalesce into one: the lists are the whole payload, and merging them would hide the first swap's from a client that was slow to read.
An account removed by a swap travels as `state.remove` of `account:<name>` and needs no kind of its own.
The daemon's own `Change` type also names `mailbox.counts_changed`, `draft.removed` and `outbox.counts_changed`, which are not wire kinds: those changes travel as `state.invalidate` and `state.remove`, and the kinds listed here are the whole of what a client sees.

### `sync.completed`

One sync tick finished, and the payload is everything it did.
A tick is a command outcome rather than a resource's state, so the event names no resource, reduces into no snapshot, and a client that bootstraps between two ticks learns about neither.
The one trace it leaves in a later bootstrap is the account's `sync_health` verdict, read from the daemon's `last_sync` ledger at capture time ([Bootstrap](#bootstrap)); this event is what keeps that field current afterwards.

| field | type | meaning |
|---|---|---|
| `account` | string | the account the tick belongs to |
| `severity` | `"ok"` \| `"warning"` \| `"error"` | how a client presents it |
| `saved` | u64 | messages ingested as new rows |
| `skipped` | u64 | messages the store already held |
| `flags_updated` | u64 | rows whose flags were updated from the server |
| `pruned` | u64 | rows deleted because the server no longer lists their UID |
| `prunes_deferred` | u64 | rows found vanished and not deleted, because the pass came back short |
| `uid_rebound` | u64 | rows matched by Message-ID to the new UID of their message: a locally moved row reaching its destination, or a row a UIDVALIDITY reset renumbered |
| `uidvalidity_resets` | u64 | mailboxes refetched in full after a UIDVALIDITY mismatch |
| `bodies_truncated` | u64 | mailboxes stopped at the body-fetch deadline with mail still to download |
| `non_converging` | array of string | mailboxes that downloaded the same UIDs again, sorted and deduplicated |
| `failed_mutations` | u64 | queued mutations that failed and were rolled back |
| `error` | string or null | the engine's error rendered with `{:#}`, `null` on a tick that ran |
| `given_up` | array, optional | every message of the account the sync has given up on for now and holds no row for, after this tick (PERSO-334) |

Every key but `given_up` is present on every payload, so a client never branches on an absent one, and a tick that did not fail carries `"error": null` rather than an empty string.
`given_up` is additive: absent when empty and from a daemon that predates it, which a client reads as an empty list.
It is the account's whole list as the store stands after the tick, not the tick's share, so a client replaces what it holds with it; a failed tick carries none and leaves the list as the last tick that ran left it.
Each entry is `{mailbox, uid, kind, reason, retry_at}`: the mailbox's store key and the IMAP UID, which are all mp knows of a message it never stored; `uid` is `null` for a Graph message, whose store key is a 63-bit hash of its Message-ID that means nothing to a user and that a JavaScript number cannot hold, and whose `reason` names the Message-ID instead.
`kind` is `refused` (the server would not send it when asked for it alone) or `unwritable` (mp could not store what it sent); `reason` is the server's words for a refusal and mp's for the other.
`retry_at` is when mp asks the IMAP server again, RFC 3339; it is `null` for a Graph message, which only a full sync from the TUI or the desktop app asks for again, because a quick pass on a delta token walks the changed messages only.
The list stops naming a message once a whole, trusted listing of its mailbox no longer has it (deleted or moved elsewhere, or below a `status-only` folder's window), and a folder the account no longer syncs takes its entries with it; one the last `LIST` only left out is missing, so its entries are hidden and come back with it.
It raises no severity: a message given up on stays listed on every tick until it arrives, and a warning on each would say nothing new.
The payload does not list the mail the tick brought in: a client notifies from `mail.arrived`, published once the blocked senders and the hooks have judged it (PERSO-186, PERSO-306).

The severity is decided in this order: an `error` that is not null is `error` whatever else the tick did; otherwise a non-empty `non_converging` **or** a `failed_mutations` above zero is `warning`; otherwise the tick is `ok`.
`bodies_truncated` and `prunes_deferred` never raise it: a deadline stop is progress, because the mailbox has more mail on the server and the next tick resumes from the same cursor, and a deferred prune is a suspended deletion rather than a failure.
The daemon decides the severity and the wire carries it; a client applies what it was sent rather than deriving its own, because a client that recomputed could disagree with the daemon after a rule change and present a warning tick as clean.

The payload carries no formatted string.
The TUI's status line and `mp sync`'s lines are derived from it by `mp_client::format::sync_status_line` and `mp_client::format::sync_cli_lines`, which are pure functions over the payload and hold every wording in one place.
The same module holds the drain report lines a pass's `operation.progress` reports render to, `outbox_drain_line`, `mutations_drain_line` and `drain_failed_line`, and the `TAIL_LABEL` a tail phase earns.

`sync.completed` is a lifecycle event and coalesces with nothing.
Two ticks are two facts about two moments: merging an earlier warning into a later clean tick would present that tick as clean, which is exactly what the severity exists to prevent.
A queued outcome therefore also survives a queue overflow's discard, because no re-bootstrap would bring it back.

### The undo-send hold

The four `send.hold_*` kinds all carry one `mp_protocol::send::HoldStatus`, which is also one row of `send.hold_status`'s answer: a client decodes one shape whether it watched the countdown start or joined halfway through it.

| field | type | meaning |
|---|---|---|
| `operation_id` | string | the id the send answered with, which is what `send.cancel_hold` names |
| `account` | string | the account the message would go out from |
| `draft_id` | string | the `id:` of the draft that is waiting; the first of them for a batch |
| `subject` | string | its subject, empty when it has none |
| `hold_secs` | u64 | the window it was armed with, which is `email.send_hold_secs` |
| `remaining_secs` | u64 | what is left of that window, `0` once it fired or was cancelled |
| `fires_at` | string | when it fires, RFC3339 in UTC, so a late client renders a deadline |
| `origin` | string | the kind word of the client that asked: `tui`, `cli` or `gui` |

`send.hold_started` arms one, `send.hold_tick` reports one second of it, `send.hold_fired` says the send is on its way, and `send.hold_cancelled` says it is not and the draft is untouched.
All four are lifecycle events: a countdown is a run of facts about moments, and two ticks merging into one would present the later remainder as the earlier one's.
The remainder travels rather than being derived, because a countdown computed from a local clock drifts against the daemon that owns the timer and two windows would then disagree about one send.

The window is the daemon's: `hold` is a boolean, and `email.send_hold_secs` is read daemon-side from the configuration `config.get` already serves.
A caller that passes no `hold` bypasses the hold entirely, which is how `mp draft send` and `mp draft send-approved` keep `ANO-7` true without a line of client code, and `send_hold_secs = 0` fires at once, publishes no `send.hold_*` event and leaves `send.hold_status` empty.

When the last client disconnects the daemon cancels every live hold and leaves the drafts approved, which is what killing the TUI did before the hold moved.
A client that merely closed *its* window while another is connected cancels nothing: `send.*` is durable, and a send the user confirmed is not undone by a socket closing.

### Delivery, coalescing and caps

`state.bootstrap` returns a snapshot and the revision it was taken at, as one serialised operation.
Events with a higher revision are queued during that operation and released in revision order after the response frame, so a client applies every change exactly once.
An event frame and a response frame never interleave: a connection writes one whole frame at a time and answers a request before it sends an event.
A second `state.bootstrap` on one connection empties that connection's queue: everything in it predates the snapshot the client is about to apply.

Each connection has its own outbound queue, and equivalent events coalesce in it while they wait.
A `state.invalidate` merges with a queued one for the same resource and the same scope; a replacement merges with a queued one of the same kind for the same resource, or, for a kind that names no resource, with any other of that kind.
The merged entry takes the newer payload and the newer revision and moves to the tail, so what a client receives is still in revision order.
A `state.remove` and a lifecycle event merge with nothing.

The queue holds at most **512 events** or **4 MiB** of payload, whichever binds first.
A client that stops reading therefore costs the daemon a bounded amount of memory and delays nobody: connections are served independently, and a blocked write never holds up the state or another client.

When a push would exceed either cap the queue overflows: every queued domain event is discarded, the queue is poisoned, and one `state.resync_required` notification is sent with `params` of `{instance_id, reason}`, where the reason is `event_queue_overflow`.
A poisoned queue accepts no further domain event until the client calls `state.bootstrap` again, which clears the poison: sending more would build a state nothing on the daemon's side corresponds to.
Lifecycle events are the exception and survive both the discard and the poison, because no snapshot carries them and a re-bootstrap would not bring them back.
They do not survive the re-bootstrap itself: a second `state.bootstrap` empties the whole queue, lifecycle events included, so a progress report queued behind a resync is lost where the same report queued behind an overflow is kept.
A client therefore re-queries after every re-bootstrap rather than waiting for a replay (#0121): the undo-send holds come back in the snapshot's `holds`, and each operation it still awaits comes back through `operation.status`.
Keeping them instead would need every client to apply a lifecycle event at or below its watermark without moving it, a change to `StateTracker` and to each client's event application that the re-query makes unnecessary.
A terminal answer is settled exactly as the lost `operation.finished` would have been, a live one stays awaited because its finish now arrives above the watermark, and an id the daemon refuses (forgotten past the 256-operation window) is dropped.
After a daemon restart every awaited id is dropped without asking, since operation ids are only ever the issuing instance's; the TUI does all of this in `requery_operations` (`clients/tui/src/events.rs`).
If the control notification itself cannot be written, the daemon closes that connection and keeps serving every other one.

The `message.rows` chunks of a `message.list_stream` bypass this queue.
Each connection has a second, bounded channel of encoded row frames, four chunks deep, which is the queue's own 4 MiB, and the stream's producer parks when it is full, so a client that stops reading costs the daemon those four chunks and no more.
The writer picks its next whole frame in a fixed order: a pending answer, then a row frame, then the outbound queue.
The producer publishes `operation.finished` only after its last chunk is in the channel, and the writer prefers the channel to the queue, which is what puts every chunk ahead of a `succeeded` or `failed` finish.
A row frame carries its operation's cancel token, and the writer drops a frame whose token is shut instead of writing it: a cancel shuts the token before it publishes the finish, so no chunk is written after a `cancelled` finish.
Row frames are not coalesced, never overflow the queue and never cause a `state.resync_required`.

A client that receives `state.resync_required` discards its state and calls `state.bootstrap`.

### Notification methods

Five methods travel as notifications, and a client that reads frames off the socket has to recognise all five.

`state.event` carries one event envelope, `{instance_id, revision, kind, payload}`, and is what every kind above arrives as.
`state.resync_required` carries `{instance_id, reason}` and is the control notification an overflow sends.
`daemon.stopped` carries `{instance_id, clean, unsettled}` and is sent **only** on the connection that asked the daemon to stop, as the last frame before that connection closes.

`daemon.stopped` is a method of its own rather than an event because the asking connection is pre-handshake and therefore not subscribed to anything: the report has to reach `mp daemon stop`, and the stop's own answer was flushed long before the daemon knew how the shutdown went.
`clean` is whether everything settled inside the grace, and `unsettled` names what did not, as `operation.status` objects in the order `pending` carried them.
A daemon stopped by a signal sends no report, having no connection to send it on.

`message.rows` carries `{offset, operation_id, rows}`, one chunk of a `message.list_stream`, and is sent only on the connection that called it ([The streamed listing](#the-streamed-listing)).
It is a method of its own rather than a `state.event` kind for the reasons given there: it is addressed to one connection, takes no revision and bypasses the outbound queue.
A client that never calls `message.list_stream` never receives one.

`message.conversations` carries `{offset, operation_id, rows}`, one chunk of a `message.list_conversations`, on the same terms as `message.rows` ([The conversation listing](#the-conversation-listing)).
It is a method of its own rather than a second row shape under `message.rows`, so a client decodes each chunk straight from its bytes by the frame's prefix without a type switch.

## Fixtures

`crates/mp-protocol/fixtures/` holds one committed example per public shape, and `tests/daemon_protocol_fixtures.rs` checks them on every run.

A fixture is stored canonically, which means `serde_json::to_string_pretty` of its own content plus a trailing newline: two-space indentation and alphabetically sorted keys.
A diff on a fixture is therefore a protocol change and never a reformat.

The file name selects the type a fixture must parse into: `*.request.json` is a request and `*.response.json` a response, read first so a call of the `event.*` family is one, then `error.*` an error response, `event.*` a bare event envelope and `notification.*` a notification.
Parsing a fixture and serialising it back must reproduce the file's JSON exactly, which is what catches a field the type forgot or invented.
A new fixture whose name matches no rule fails the suite rather than being skipped.

`state.bootstrap` has two fixtures: `state.bootstrap.response.json`, a healthy daemon's answer with an empty `diagnostics`, and `state.bootstrap.diagnostics.response.json`, whose `diagnostics` carries one failing check.
Both have their member set pinned down to one account and one check entry, and both decode as `mp_protocol::state::Bootstrap`; the second is in its current shape throughout, so it also survives that typed decode unchanged.

The conversation listing has five: `message.list_conversations.request.json`, `message.list_conversations.response.json`, which decodes as `MessageListStreamStarted`, `notification.message_conversations.json`, which decodes as `ConversationRowsChunk` and whose rows' `latest` are the rows of `message.list.response.json` unchanged, and `message.thread.drafts.{request,response}.json`, the expansion with its two parameters and a draft member.

The server calendar has nineteen: a request and a response for each of `calendar.list`, `calendar.set_visibility`, `calendar.view`, `event.cancel`, `event.create`, `event.delete`, `event.get`, `event.respond` and `event.update`, and `notification.calendar_changed.json`; `mp_protocol::calendar`'s own test decodes them into their types, and `calendar.view.response.json` re-encodes to itself, so the wire event cannot drift from the daemon's serialisation.

Free/busy has three: `calendar.freebusy.request.json`, `calendar.freebusy.response.json` and `notification.calendar_freebusy_finished.json`, the `operation.finished` whose result is a `CalendarFreeBusyResult` with an outside address's error; `mp_protocol::calendar`'s own test decodes them into their types and re-encodes the params and the result to themselves.

The calendar reminders have eight: a request and a response for each of `calendar.reminders`, `calendar.dismiss_reminder` and `calendar.snooze_reminder`, `notification.calendar_reminder.json` and `notification.calendar_reminders_changed.json`; `mp_protocol::reminder`'s own test decodes them into their types.

The streamed listing has three fixtures: `message.list_stream.request.json`, `message.list_stream.response.json`, which decodes as `mp_protocol::listing::MessageListStreamStarted`, and `notification.message_rows.json`, which decodes as `MessageRowsChunk` and carries the rows of `message.list.response.json` unchanged, so the two row shapes cannot drift apart.

## Protocol changelog

### Version 1

Initial version, introduced with the daemon in #0120 and completed in #0121.
One entry, because nothing shipped against version 1 before it was whole: the two tickets are phases of one migration and no client outside this repository has spoken it.

**Transport.**
Newline-framed JSON-RPC 2.0 over a Unix-domain socket, with a 1 MiB request frame cap inclusive of the terminator.
A response above the 16 MiB response cap is a `frame_too_large` error carrying `{limit, seen}`, the same pair an oversized request earns.

**Handshake and lifecycle.**
The `initialize` handshake with the client, protocol, capabilities, and identity params, and the daemon, protocol, instance, capabilities, platform, lifecycle, and config-status result.
A `client.type` outside `cli`, `tui` and `gui` is `-32602`, because a method that branches on the caller may not be handed a fourth kind.
The `daemon.status` and `daemon.stop` methods, reachable before the handshake, and the `not_initialized` gate on everything else.
The advertised capability list is the two lifecycle methods followed by the dispatcher's table in method-name order, derived rather than written out, then the behaviours the daemon promises beyond its methods (`list.patch.complete`, `conversation.patch.complete`).

**Errors.**
The error table above, codes `-32000` to `-32010`.

**Methods.**
The read-only `account.list`, `mailbox.list`, `message.get`, `message.list` and `message.search`, all behind the handshake and none taking an engine lock.
`message.get` addresses one message by `"<mailbox>/<uid>"` or by the `mp mail show` selector grammar, exactly one of the two, and returns the `mp mail show --json` record with `body` omitted when it was not asked for and `null` when the store cannot produce one; `message.search` mirrors the `mp mail search --local` flags, names `--body` `body_query` on the wire, and answers in the store's ranking order; `message.list` gained `projection`, whose `envelope` value returns the `mp util dump-mailbox --json` records of one account across every selected mailbox, `mailbox` accepting a name, an array or `null`.
`account.list` reports the account states `ready` and `blocked` from a read-only store probe; `mailbox.list` returns the sidebar hierarchy of one account with the three counts `total`, `unread` and `badge` per mailbox; `message.list` spells an unlimited listing as `null`, refuses a mailbox the account does not have with `-32602`, and carries both dates per row, the derived `date_sort` and the stored `date_display`, so a listing renders from the wire alone.
The `state.bootstrap` method, whose result carries the negotiated `capabilities` of the calling connection, a `revision` that is never `0`, and a snapshot of `accounts`, `mailboxes`, `drafts`, `outbox`, `holds`, `operations` and `diagnostics`, with one key per account in the three maps.
Its `operations` array lists the daemon's unsettled operations in start order, each rendered as an `operation.status` result.
The `operation.status` and `operation.cancel` methods, the five operation states, `-32602` for a cancel or a status on a terminal or unknown operation, the `cancel_scope` declaration of `durable` or `client_scoped`, and the rule that a disconnect cancels only that connection's non-terminal client-scoped work.
Every method declares a kind (`Query`, `Command`, `Operation`, `ClientIntegration`), a `since` of at least `1`, and a `cancel_scope`.

**State and events.**
The `state.event` and `state.resync_required` notifications, and the `{instance_id, revision, kind, payload}` event envelope.
The register-before-capture ordering and the watermark that drops every revision at or below the captured one, which together make a change around a bootstrap arrive exactly once.
The event kinds: `state.invalidate` `{resource, scope}` and `state.remove` `{resource}`, the replacements `account.state_changed` `{account, state}`, `draft.changed` `{account, id, path, to, subject, status, valid, ready, server?, version?}` and `draft.invalid` `{account, id, path, diagnostics}`, and the lifecycle kinds `operation.progress`, `operation.finished`, `sync.completed`, `config.changed`, `config.invalid` and `signature.changed` `{name, path}` with the payloads above.
The `draft.*` family, which is the ten methods above with the `mp_protocol::draft` result types, the fresh-scan resolver behind `draft.path`, and the `draft_invalid` refusal `draft.approve` introduced; `draft.discard` `{account, id|selector, force?}` -> `{account, id, selector, status}` and its sweep `{account, sent: true}` -> `{account, cleared, kept}` joined it in P4-U8, with `force` required for an `approved` draft alone and `sent` beside any address `-32602`.
The two message mutations, `message.archive` and `message.delete` `{account, id|selector, mailbox?}`, both durable commands that resolve the backend before they touch the store, drain the op they owe the server before answering, and report a missing credential as `-32603` with `{account}`.
The three handle methods, `message.materialise_attachment` `{account, id|selector, mailbox?, part}` and `message.materialise_html` `{account, id|selector, mailbox?}` -> `{handle, path, name, bytes, expires_at}`, and `message.release_handle` `{handle}` -> `{}`, with the `"<mailbox>/<uid>"` message id, the ten-minute default lifetime, the `<data_dir>/runtime/handles/<handle>/<name>` layout, and the pin that keeps the retention sweep off a blob a client has open; the `{selector, mailbox?}` addressing and the `name` field were added in P4-U8, both additive.
The snapshot's draft row, `{id, path, to, subject, status, valid, ready}`, which a `draft.invalid` reduces into with `status: "invalid"` and `valid: false`.
The coalescing rules above, the 512-event and 4 MiB per-connection caps, `event_queue_overflow` as the reason an exceeded cap resyncs a client, and the survival of lifecycle events across a discard and a poison.
The `sync.*` family, which is `sync.quick` and `sync.full` as durable operations over `{account, limit?, mailbox?, dry_run?}` (`limit` on the quick pass alone) and `sync.watch` as a client-scoped one over `{account, mailbox?}`, joined in P4-U10 by `mailbox.list_server` `{account}` and `message.list_server` `{account, mailbox, limit, criteria?}`; with them the five phase names `head_outbox`, `head_mutations`, `body`, `tail_outbox` and `tail_mutations` that an `operation.progress` of a pass carries, the `{blocked, outcome}` result, the `local_only` account state on `-32006`, and the INBOX-only refusal of `sync.watch` with `{account, mailbox}`.
The `send.*` family, which is `send.approved` `{account}`, `send.draft` `{account, selector|id}` and `send.invite` `{account, subject, start, to?, cc?, end?, duration?, all_day?, zone?, location?, description?, uid?, sequence?, request_id?, signature?, no_signature?}` as durable operations answering with `{operation_id}`, `send.outbox_retry` `{account, row_id}` as a fourth, `send.outbox_list` `{account}` as a query and `send.outbox_discard` `{account, row_id}` as a command; their result types are `mp_protocol::send` (`SendOutcome`, `ApprovedOutcome`, `OutboxListing`, `OutboxRow`, `OutboxCounts`, `OutboxRetryOutcome`, `RecipientOutcome`, `SentCopy`) and every one of them is path-free.
`send.outbox_discard` of a row that carries a version of an invitation (an iMIP `REQUEST` or `CANCEL`) that some recipient may hold (one took it, the server took it whole and its copy is not filed, or a submission came back with no verdict for one) files that copy in the account's local Sent mailbox at once, so the organizer's agenda keeps the version and a later `event.update` or `event.cancel` is built on it at a higher `SEQUENCE` (PERSO-204); a copy that cannot be filed fails the discard. On an account that files its own Sent copies (no server that saves them itself, no `save_to_sent = "never"`, not Graph) the row is then not dropped but kept in `sent_pending_append`, marked discarded, so the next outbox pass APPENDs the copy to the server's Sent folder and a store rebuilt from the server finds it there; the server's copy and the local one are one message, and a store rebuild before that pass files the local copy again from the carried row (PERSO-304). Such a row is out of `send.outbox_list`, its rows and its counts, holds back no later change of the invitation, and releases the draft it was sent from; `send.outbox_discard` and `send.outbox_retry` of it are `-32602` (`outbox row <id> was discarded already; its copy is filed in <mailbox> on its own`), and such a row is given up only when the server itself answers the Sent search or the APPEND with a refusal (`NO` or `BAD`) a week or more after its first refusal since the discard; a server that could not be reached never ends it, and neither does a `NO` whose RFC 5530 code says the server is busy or the session is the matter (`UNAVAILABLE`, `INUSE`, `LIMIT`, `SERVERBUG`, `CONTACTADMIN`, `AUTHENTICATIONFAILED`, `AUTHORIZATIONFAILED`, `EXPIRED`, `PRIVACYREQUIRED`). A row given up is `done` with a note in `last_error` saying the copy could not be filed in Sent on the server and the version exists only on this machine; `send.outbox_list` lists it (with `partial` false, and counted among `failed`) until a `send.outbox_discard` removes it. A discarded row a store rebuild parks in `failed`, its state unreadable, is listed as well and a `send.outbox_discard` removes it; no discarded row is ever sent again, so `send.outbox_retry` of one is `-32602` (`outbox row <id> was discarded, so it is not sent again; discard it to remove it`). Graph rows and accounts that file no copy of their own are dropped after the local filing, as before. A discard that files one publishes `calendar.changed` for the account and names `calendar:<account>/imip` among its affected resources, since the agenda now lists the kept version, so an open agenda reads it again. A plain mail, a reply, and a version nobody can hold (never submitted, or refused for good by every recipient) are dropped whole, as before.
None of the three sends takes a `hold_secs` or a `countdown`, and a caller that names a window of its own is `-32602`; `send.invite` takes no `hold` in any form, since an invitation has no undo key behind it.
P6-U2 added the `hold` boolean to the other two and the two hold methods, below.
`send.invite` refuses a Graph account with the `ANO-4` sentence before it looks at anything else about the invitation, carrying `{account}`; `uid` is the client's, so the UID a user read in the preview is the UID that goes out, and `signature`/`no_signature` are the CLI's `-s` and `--no-signature`, since an invitation has no draft body to carry a signature in; `zone` reads a wall-clock `start` and `end` as `event.create` does (the daemon's own zone when absent), and `all_day: true` refuses a time where a bare date belongs, which `mp event create` on an account without a server calendar passes on (PERSO-437).
`request_id` is the client's id for one invitation, made when its form opens and sent with every try: the outbox row keeps it with a hash of what the invitation says (every parameter but the account, `uid` and `request_id`), so a second request with the id and the same content mails nothing and settles with the first one's outcome, once that one has settled and after a daemon restart too.
While the outbox cannot be read, a request with an id is refused and says to try again, since nothing tells whether the invitation went out.
A second request with the id and other content is `-32602`, since the first version is out or on its way, and an id whose first try ended with proof that nobody has the message sends as a new one, whose outbox row replaces the first; without the parameter every request is an invitation of its own.
A daemon from before the parameter refuses it by name (`send.invite has no request_id parameter`), and a client then asks again without it (`mp_client::session::lacks_param`).
An update of an invitation already sent names that invitation's `uid` and a higher `sequence`, a `u32` that is `0` when absent and is checked after the Graph refusal (#0140).
A bare-date `start` (`2026-12-24`) is an all-day event: `end` is then the last day, inclusive, `duration` a whole number of days, and neither is needed.
`send.outbox_list` answers `ever_used: false` for an account with no store rather than refusing, because "nothing has been queued yet" is a fact a client renders and not an error.
A send of any of the four lets go of a refusal of the account's SMTP login, or of a Graph account's sign-in, on the daemon's list, so it asks the server again (PERSO-296); one the server refuses at the login fails, its message kept `pending_send` in the outbox with no attempt spent, with an error that says so and names `mp config set-password -A <account> smtp`, and the drains after it do not log in again until a send, `config.set_password` or a new sign-in (`config.oauth2_login`) lets go of the refusal or the hour is out; the last two also ask the account's drain at once, so what waited behind the refusal goes out without waiting for the next tick.
`send.outbox_retry` accepts a `failed` row, which it re-arms, and a `sent_pending_append` row whose APPEND has already been attempted, which it re-drives behind the Message-ID dedup search; anything else is `-32602`, except while another retry for the same account is running, when the row's state is that retry's to decide and the second call is admitted and settles on what it finds.
The admin slice (P4-U14) added three families' worth of methods and three to `config.*`, every one of them since 1 and `durable`, and every one taking a required `account` with no `all_accounts`: the loops and the "default account" are the client's, over `config.get`'s list in configuration order.
`contact.search` `{account, query, limit}` -> `{account, query, contacts}` and `contact.stats` `{account}` -> `{account, total, sent_to, sent_cc, received, built_at, cache_path, top}` are queries over the frecency index, `top` holding at most ten rows, whose counts are the mail ever seen: a deleted message lowers none, and a rebuild counts it still (PERSO-237); `contact.rebuild` `{account}` is an operation reporting `{phase: "contacts", message: "<account>"}` and settling `{account, contacts, kept, saved, cache_path}`, where `saved` is `written`, `refused_empty` or `refused_shrunk` (#0067).
Both queries build the index before they answer when the account has no `contacts-cache.json`, and when the cache's `extractor_version` is not this build's `mp_core::contacts::EXTRACTOR_VERSION` (a cache written before the stamp existed reads as 0), so the first read after an install that changed the observation rule indexes the store first, whichever client asked (PERSO-234); reads that arrive while that build runs wait for it rather than starting their own, and a build the guard refuses serves the kept cache, stamped so the next read does not walk the store again.
`calendar.rebuild` `{account}` settles `{account, resolved, invites_seen, replies_seen, cancelled}` and writes nothing; `calendar.rsvp` `{account, selector|row_id, mailbox?, response}` settles `{account, selector, response, subject, organizer, message_id, delivered, refused?, queued?, parked?}`, the last three as on `event.respond`, `response` being exactly `accept`, `tentative` or `decline`, and refuses a Graph account with the `ANO-4` sentence and `{account}` before it examines the selector.
Like the four sends, `calendar.rsvp` and an `event.respond` answered by iMIP reply let go of a refusal of the account's SMTP login on the daemon's list when they run, so they ask the server again rather than failing from the list (PERSO-296).
`diagnostic.store_gc` `{account, dry_run, force}` settles `{account, dry_run, cap_bytes, before_bytes, after_bytes, evicted_bytes, evicted, decision}`, the decision being `{kind: "under_cap", cleared_marker}`, `{kind: "warned_first_breach"}`, `{kind: "refused_too_much", would_evict_bytes}` or `{kind: "evicted"}`.
`config.cutover` `{account, dry_run}` settles `{account, dry_run, drafts: {imported, already_indexed, skipped, collisions}, remnants: [{path, md_files, bytes}]}`, with `skipped` and `collisions` already rendered as the sentences the report prints; `config.oauth2_login` `{account}` reports `{phase: "device_code", done: 0, total: null, message: "<verification_uri> <user_code>"}` and settles `{stored, account, kind, key}`, the browser launch staying client-side (`INT-04`); `config.reset_secrets` `{}` -> `{removed: [path]}` is a command naming the secrets file first and then the token caches, in path order.
Four of these results carry a path deliberately, because the command prints one and a client cannot compute it: `contact.stats.cache_path` and `contact.rebuild`'s settled `cache_path`, `config.cutover`'s `remnants[].path` and `drafts.imported[]`, and `config.reset_secrets`'s `removed[]`, beside `config.get`'s `path`.
`config.get`'s `config` is the *effective* configuration, which means after serde defaults and not after the engine's clamps: a configuration that omits `smtp.port` reports `465` and one that omits `imap.port` reports `993`, where the pre-daemon binary printed `0` for both.
P5-U2 added `mp_protocol::state`, the typed decode of the `state.bootstrap` result described above, which is a client-side shape and moves nothing on the wire.

P5-U4 widened three shapes, additively, for the TUI's query layer; no field was renamed, none was dropped, and no command's output moved.
A `message.list` row gained `id` (`messages.id`, and the `row_id` address below), the five columns a list and a header pane render and a CLI listing does not (`to`, `cc`, `reply_to`, `bcc`, `is_invite`), and a fourth flag axis, `flags.flagged`; `cc`, `reply_to` and `bcc` are nullable where `to` is flattened, because a client prints them only when they are there.
`message.get` gained `row_id` as a third address beside `id` and `selector`, still exactly one of the three.
`draft.list`'s row gained `cc` and `date`, the index's own columns, for a client that lists drafts beside received mail.
The fixtures and the key lists that pin these shapes moved with them (`crates/mp-protocol/fixtures/message.list.response.json`, `tests/daemon_read_only_methods.rs`, `tests/daemon_protocol_fixtures.rs`, `tests/daemon_draft_slice.rs`), which is what a protocol change costs.

P5-U6 added three methods and one parameter, additively; no field was renamed, none was dropped, and no command's output moved.
`message.move`, `message.set_flag` and `message.set_read` are the daemon surfaces of `MSG-03`, `MSG-04` and `MSG-05`, durable commands in the shape `message.archive` already had.
They are declared in a spec array of their own (`MESSAGE_QUEUE_METHOD_SPECS`) rather than in `MESSAGE_MUTATION_METHOD_SPECS`, whose length is pinned at two by `tests/daemon_mutation_slice.rs`; `MESSAGE_SERVER_METHOD_SPECS` is the precedent, and the split is a Rust-side fact that changes nothing on the wire.
All five mutations gained `settle`, defaulting to `true`, so every existing caller is byte-identical and the three shapes the CLI prints did not move.
The capability list a handshake advertises grew by those three names, which is the derivation working rather than a change to it.

P5-U6's second half added four more, all additive, for the ten action sites the TUI still reached the library through; no field was renamed, none was dropped, and no command's output moved.
`draft.reply` and `draft.forward` gained `row_id` on `source`, a third address beside `id` and `selector` and still exactly one of the three, in the shape P5-U4 gave `message.get`.
The same two gained `headers` `{to, cc, bcc, subject}`, an all-four-fields override of the built draft's recipients and subject, for a compose wizard that collects them before the draft exists.
`calendar.rsvp` gained `row_id` beside `selector`, for the same reason: an agenda row carries a `messages.id` and not a selector.
`sync.quick` and `sync.full` answer with `new_inbox_mail` beside `blocked` and `outcome`, the inbox arrivals a desktop notification reads (#0009); it is a sibling of the outcome and not a member, because the outcome is the payload published to every client.
No fixture and no pinned key list moved for any of the four: each is a new optional parameter or a new key of an operation result that nothing pins exhaustively.
`message.search`'s local pass gained nothing at all, which is what `search::to_query_string` exists for: a client holding a parsed query renders it back into the grammar the method reads rather than putting an engine enum on the wire.

P5-U8 added one field and turned one thing on.
`sync.completed` gained `new_inbox_mail`, `[{from, subject}]` for every message the tick ingested into an inbox and `[]` for a tick that ingested none, which is what carries the desktop notification of #0009 now that the watcher runs in the daemon: nobody asks a runtime for its tick, so its answer has no reader and the event is the only carrier left.
It is `default` on the way in, so a payload written by a daemon that predates it decodes as a tick that notified about nothing.
`sync.quick` and `sync.full` keep their sibling `new_inbox_mail`, which now reports the same list whether the pass went through the guarded path or through the runtime's tick.
`crates/mp-protocol/fixtures/notification.sync_completed.json` is the fixture for it, and `tests/daemon_sync_outcome.rs`'s payload key list is fourteen names.

#0133 added one lifecycle kind, additively: `mutations.rolled_back` `{account, failed}`, typed as `mp_protocol::events::MutationsRolledBack`, published when the debounced drain a `settle: false` mutation schedules rolls queued mutations back.
No method, parameter or existing payload moved, and a client that does not know the kind ignores it and learns about the rollback from the next tick's reload.
`crates/mp-protocol/fixtures/notification.mutations_rolled_back.json` is its fixture.

P5-U10 added three queries, all additive; no field was renamed, none was dropped, and no command's output moved.
The first, `calendar.events` `{account}` -> `{account, events}`, answered one account's agenda as `mp_protocol::calendar::AgendaEvent` rows until PERSO-200 removed it.
`message.invite` `{account, id|row_id|selector, mailbox?}` -> `{account, row_id, event}` answers one message's invitation card, the same fold over one payload; `message.ics` with the same address -> `{account, row_id, ics}` answers the row's raw `invite.ics` blob, base64 in the standard alphabet with padding, because a blob is bytes and a JSON string is not.
Both answer `null` for a row that carries no iMIP payload rather than refusing: a non-invite is the ordinary case, and the preview shows no card for one exactly as it always did.
The two `message.*` reads are declared in `MESSAGE_INVITE_METHOD_SPECS`, an array of their own for the reason `MESSAGE_QUEUE_METHOD_SPECS` is one: the existing arrays are pinned by tests written about the slices that created them, and the split is a Rust-side fact the wire never sees.
The capability list a handshake advertises grew by those three names, which is the derivation working rather than a change to it.
`mp_protocol::calendar` also now owns `EventFrontmatter` and `EventAttendee`, which were `mailypoppins::types`': pure serde structs both ends of the socket need, re-exported from the root crate under their old paths, so nothing about the YAML frontmatter they also serialise moved.

Account runtimes are on by default from the same unit, which is not a wire change but is a change to what a client sees: `daemon.status` and the bootstrap snapshot report `ready` for an account whose runtime holds the engine lock, `blocked` for one whose lock is held elsewhere **and** for one that has no local store yet, and `opening` only while a start is in flight.
An account with no store is deliberately not given one: materialising an empty database would turn the `-32006` refusals of the read and mutation families into empty answers for an account the user has not set up, so it is reported blocked with the sentence that says to run `mp sync`.

P6-U2 moved the undo-send hold into the daemon (`SND-04`) and added two methods, one optional parameter and four event kinds, all additive.
`send.draft` and `send.approved` gained `hold: bool`, defaulting to `false`, and answer `{operation_id, held: true}` when one was armed and `{operation_id}` when none was; the window itself is not a parameter, because the daemon resolves `email.send_hold_secs` from the configuration it already serves through `config.get`, and a client that passed a number would leave the policy in the client under a longer name.
`send.hold_status` `{account?}` -> `{holds: [HoldStatus, …]}` is a query, and `send.cancel_hold` `{operation_id}` -> `{cancelled: true, operation_id, revision}` is a command any connection may call, which is what makes cancelling from a window that did not send possible; both are durable and served from protocol 1.
An `operation_id` naming no live hold is `-32602`, and so is one whose hold has already fired: a cancel is not a recall.
The four kinds `send.hold_started`, `send.hold_tick`, `send.hold_fired` and `send.hold_cancelled` each carry one `mp_protocol::send::HoldStatus`, and `mp_protocol::send::HoldListing` is `send.hold_status`'s result; the fixtures are `crates/mp-protocol/fixtures/notification.send_hold_tick.json`, `send.cancel_hold.request.json` and `send.hold_status.response.json`.
A cancel settles the operation the send answered with as `cancelled`, so `operation.status` agrees with the event.

P6-U4 made the shutdown graceful: one parameter, two members of an existing result, one event kind, one notification method and one filled snapshot array, all additive.
`daemon.stop` gained an optional `grace_secs` and now answers `{stopping: true, grace_secs, pending}` where it answered `{stopping: true}`; a client that ignores the two new members is byte-identical to one written against the old shape.
Absent means the default of 10 seconds and an explicit `0` means no waiting: a parameter is explicit where an environment hook is ambient, so zero is honoured rather than read as unset.
`pending` and `unsettled` both carry the `operation.status` object, in start order, so nothing new has to be parsed to render either.
The kind `daemon.shutting_down` carries `{grace_secs, pending}` to every bootstrapped connection, and the notification method `daemon.stopped` carries `{instance_id, clean, unsettled}` to the connection that asked, as its last frame; the fixtures are `crates/mp-protocol/fixtures/daemon.stop.request.json`, `daemon.stop.response.json`, `notification.daemon_shutting_down.json`, `notification.daemon_stopped.json` and `error.shutting_down.json`.
`-32009 shutting_down`, reserved since the error table was written and unreachable until now, is the answer to every method from the instant a stop is accepted, `initialize` included, with exactly two exemptions: `daemon.status`, which is how `mp daemon stop` watches the shutdown it asked for, and a repeated `daemon.stop`, which is not an error. The shutdown gate sits ahead of the handshake gate on purpose, since the handshake gate exempts `initialize` by construction and a client arriving during the grace would otherwise be admitted to a daemon that is leaving.
The bootstrap snapshot's `holds` array stopped being empty: it carries every window the daemon is counting down, each one the same `HoldStatus` the events and `send.hold_status` carry, so a client that joins mid-hold renders the countdown from its own bootstrap.

P5-U10c added three methods, one row field and one event kind, all additive; no field was renamed, none was dropped, and no command's output moved.
`message.materialise_markdown` `{account, row_id|id|selector, mailbox?}` -> `{handle, path, name, bytes, expires_at}` is the third materialiser, writing `store::read::render_markdown` at mode 0444 under the family's own handle directory and pinning the row's body blob for the handle's life (`RD-06`, #0075); it is the one member of the family that takes `row_id`.
`message.search_server` `{account, query, mailboxes?, limit?, exclude_message_ids?}` and `message.fetch` `{account, mailbox, message_id}` are durable operations answering with `{operation_id}` (`LST-08`, `LST-09`); the search streams one `message.server_hit` event per hit and settles `{account, query, hits, deduplicated, unreachable}`, and the fetch settles `{account, mailbox, uid, row_id, selector, already_present}`.
`message.search_server` is deliberately not `message.list_server`, which P4-U10 gave to `mp fetch`'s query.
A `message.list` row and a `message.search` hit gained `selector`, the canonical `mp://` of the row, so a clipboard copy costs no store read (`RD-07`); it is the fifteenth key of a row, and the fixture and the two key lists that pin the shape moved with it (`crates/mp-protocol/fixtures/message.list.response.json`, `tests/daemon_read_only_methods.rs`, `tests/daemon_protocol_fixtures.rs`).
`mp_protocol::listing` is the new module: `MessageListRow`, `MessageListing`, `MessageFlags` and `ServerSearchHit`, the typed decode of a listing for a client that must not link the store.
The fixtures are `crates/mp-protocol/fixtures/message.materialise_markdown.{request,response}.json`, `message.fetch.{request,response}.json`, `message.search_server.{request,response}.json` and `event.server_search_hit.json`.

P5-U10d added two methods, both additive, and no existing shape moved.
`message.thread` `{account, row_id|id|selector, mailbox?}` -> `{account, thread_id, subject, messages}` answers one conversation, oldest first and one row per `Message-ID` (`LST-10`); the rows are `mp_protocol::listing::{ThreadMessage, ThreadListing}` and carry the mailbox each copy lives in, which is the field a listing row has no use for.
`draft.create_from_message` `{account, kind, message, no_signature?, signature?}` -> `DraftCreated` builds a reply, a reply-all or a forward from a message the client holds rather than from a row the store holds, which is the one draft `draft.reply` and `draft.forward` cannot build (`DFT-08`, `DFT-09`): a server-search hit that resolved to no local row.
It is a method of its own rather than a fourth form of their `source`, because `source` is an *address* into the store and every form of it takes the family's `-32006`, while this one opens no message store at all.
The payload is `mp_protocol::draft::DraftMessage`, the subset of `ServerSearchHit` a draft is built from, and it carries no attachments: a forward built this way quotes the message and attaches nothing, which is what the client does with a server-only hit today.
The fixtures are `crates/mp-protocol/fixtures/message.thread.{request,response}.json` and `draft.create_from_message.{request,response}.json`.

P6-U8 added four methods to the `diagnostic.*` family, one event kind and one filled snapshot array, all additive.
`diagnostic.health` `{}` answers `{instance_id, version, protocol_version, uptime_secs, pid, socket, log_path, clients, accounts, holds, operations: {active}, store: {path, size_bytes}, checks}`, a statement about the live process rather than about the state a client mirrors.
`version` and `protocol_version` are deliberately not `app_version` and `protocol`: `daemon.status` is the pre-handshake lifecycle probe and answers the daemon's *range*, while health is a support document and what a support case needs is the single integer this connection negotiated.
An `accounts` entry is `{name, runtime, watcher, last_sync: {finished_at, outcome}, stuck_turn}`, `runtime` being `daemon.status`'s `opening`/`ready`/`blocked` and `watcher` being `running` or `stopped`; `last_sync` is `{null, null}` until a tick lands, and `stuck_turn` is `daemon.status`'s, `null` unless an operation has held the account's turn past the watchdog's threshold (PERSO-394).
`store` is one entry and not one per account, because the only question a health report is asked about the store is whether the cache is large.
`checks` is four fixed checks in this order - `config_loaded`, `store_open`, `socket_owner`, `log_writable` - then one `account:<name>` per configured account in configuration order, each followed by a `calendar:<name>` when the account is a `graph` one whose calendar is Graph's or one whose calendar is EWS, each `{name, status, detail}` with a `status` of `ok`, `warn` or `fail` and a `detail` that is never empty.
`calendar:<name>` is `warn` with the detail `calendar needs a re-login (mp config oauth2-login -A <name>)` while the account's token lacks `Calendars.ReadWrite` (PERSO-200), or, on an EWS account, with `the server rejected the EWS password; set it with mp config set-password -A <name> <kind>` while the login gate holds a refusal of its EWS login (PERSO-256), the prompt every client shows as `<name>: <detail>`, and `ok` otherwise; the `account:<name>` check is about the mail logins and does not name the EWS one; `config.oauth2_login` re-evaluates it once a sign-in succeeds, so the recovery reaches the clients without waiting for the sweep.
An account whose runtime serves but whose IMAP or SMTP login the server refused, while the daemon holds the refusal, is `warn` with the detail `the server rejected the IMAP password; set it with mp config set-password -A <name> imap`, or the same sentence about the SMTP password ending in `smtp`, both without the kind when the account uses one password for both logins (`shared_password`, PERSO-297), and a Graph account whose refresh Entra refused with `invalid_grant` is `warn` with `the sign-in expired or was revoked; sign in again with mp config oauth2-login -A <name>` (`mp_core::mp_command::login_rejected_detail`, the sentence the TUI and the desktop app show too, naming the first of the refused logins), the same state `account.credentials` reports as `rejected_logins` (PERSO-296); `config.set_password` and a successful `config.oauth2_login` re-evaluate it at once.
An account whose check would otherwise be `ok` but whose `config.toml` names a role folder (inbox, archive, sent, drafts, trash, junk) that the server's last listing, as the store keeps it, lacks or marks missing is `warn` with the detail `the server does not list the archive folder 'Archive' that config.toml names; a move into it fails until the folder exists again or config.toml names another`, every such folder named in role order (`... the archive folder 'Archive' or the junk folder 'Spam' that config.toml names; a move into them fails until the folders exist again or config.toml names others`), a name compared case-insensitively and on a Graph account also by the well-known folder it designates; an account never listed names none (PERSO-390).
An account blocked because another engine holds its lock is `warn` and one whose runtime never came up at all is `fail`: a second `mp` holding a lock is a normal state of a developer's machine, and a daemon that called it a failure would cry wolf.
An account whose start is still in flight is `ok` ("opening its store") for its first 30 seconds and `warn` ("still opening its store after Ns") past them, so a normal start with several accounts publishes no warning and no recovery.
`diagnostic.log_path` `{}` -> `{path}` names the file the daemon is writing, `<data_dir>/logs/mailypoppins-<date>.log`, which is the surface `docs/parity-matrix.md` `INT-02` and `OBS-05` reach the log through.
`diagnostic.logs` `{lines?, level?, since?}` -> `{path, lines, truncated}` parses that file: `lines` defaults to 200 and above 5000 is `-32602` naming the cap rather than a silent clamp, `level` is one of `trace|debug|info|warn|error` and is a *minimum*, and `since` is any RFC3339 instant compared on the instant rather than on the string.
A line is `{ts, level, target, message}`, `ts` being RFC3339 **with the offset the daemon's local zone had at that wall time** (a winter line read in summer keeps its winter offset; a stamp in the spring-forward gap takes the current one) because the file's own stamps carry none and a bundle read on another machine would otherwise lie about when something happened; `target` is `""` for a line that carries none, and a line the format does not explain is kept whole as `{null, null, "", <the line>}` and survives a `level` filter.
The answer is the tail, in file order, and `truncated` says whether older matching lines were dropped.
`diagnostic.support_bundle` `{out?, redact?}` is a durable operation settling `{path, files, redactions}`.
It writes a **directory** of five files - `config.toml`, `daemon-status.json`, `health.json`, `log.txt`, `version.txt`, reported in that order - and not an archive, because this tree links neither `tar` nor `flate2` and a user who wants one attachment runs the `tar` his machine already has; adding the archive later is a wrapper rather than a reshuffle.
`out` is absolute or it is `-32602`, the rule every path that crosses the socket follows, and absent it lands under the data directory.
`redact` defaults to `true`: the keys `password`, `client_secret`, `access_token`, `refresh_token` and any `*_secret` or `*_token` decide what is a secret, and every value so identified is struck from **every** file of the bundle with the literal `<redacted>`, `log.txt` included, because a library that logged a credential did not know it was one.
The key stays, so a reader sees that a password was set; email addresses and OAuth2 client ids stay verbatim, since a bundle without them is useless and neither is a credential.
Neither `secrets.enc` nor the token cache is ever copied, redacted or not: ciphertext is still a credential and no support case needs it.
The kind `diagnostic.check_changed` carries one check, `{name, status, detail}`, on a change of `status`, or of `detail` under `warn` or `fail`; the fixtures are `crates/mp-protocol/fixtures/diagnostic.health.request.json`, `diagnostic.health.response.json`, `diagnostic.logs.response.json` and `notification.diagnostic_check_changed.json`.
The bootstrap snapshot's `diagnostics` array stopped being empty: it carries the checks that are not `ok`, in report order, so a client that has just connected finds the daemon's current complaints without waiting for a flip that may never come.

The #0125 follow-ups typed the snapshot's three projections, which moves nothing on the wire.
`mp_protocol::state::Snapshot` carries `holds` as `HoldStatus`, `operations` as the new `mp_protocol::operation::OperationStatus` (with `OperationState`, `CancelScope` and `Progress`), and `diagnostics` as the new `mp_protocol::diagnostic::HealthCheck` (with `CheckStatus`), where all three were `Value`.
The existing fixtures decode into them unchanged; what a client gains is a decode error where it used to skip an entry it could not read.
The same follow-ups filled an account's `sync_health`, which every bootstrap had reported as `unknown` whatever the last pass did; it now reports the last completed pass's verdict at bootstrap time, as described above, and stays `unknown` only until a pass finishes.
`crates/mp-protocol/fixtures/state.bootstrap.diagnostics.response.json` is the fixture for a snapshot whose `diagnostics` is not empty, which nothing pinned before.

The desktop-client groundwork added one query, additively, and no existing shape moved.
`message.html` `{account, row_id|id|selector, mailbox?}` -> `{account, row_id, html, bytes}` answers the browser rendition `message.materialise_html` writes, inline and byte-identical, for a webview that has no use for a file or a handle.
A rendition over 8 MiB is `-32004 frame_too_large` with `{limit, seen, fallback}`, `fallback` naming `message.materialise_html`; `fallback` is a new optional member of that code's `data`, which every other `frame_too_large` still answers without.
It is declared in `MESSAGE_HTML_METHOD_SPECS`, an array of its own for the reason `MESSAGE_THREAD_METHOD_SPECS` is one, and the capability list grew by its name.
The types are `mp_protocol::rendition`, and the fixtures are `crates/mp-protocol/fixtures/message.html.{request,response}.json` and `error.message_html_too_large.json`.

#0135 added the `hook.*` family, three methods, all additive; no field was renamed, none was dropped, and no command's output moved.
`hook.list` `{account}` and `hook.test` `{account, hook, row_id|id|selector, mailbox?}` are queries, `hook.replay` with the same parameters is a durable operation, and their shapes are in [the family's section](#the-hook-family).
`config.get`'s account gained `hooks`, the account's `[[accounts.hooks]]` entries with their defaults applied, which is also what makes a reload that edits a hook restart that account's runtime; `tests/daemon_config.rs` pins the account at ten keys.
The capability list a handshake advertises grew by the three names, which is the derivation working rather than a change to it.

#0131's daemon gaps closed what the desktop client had worked around on its own side, all additive; no field was renamed, none was dropped, and no command's output moved.
`draft.reply` and `draft.forward` already took `signature` and `no_signature`; `tests/daemon_gui_gaps.rs` pins them now.
`draft.create` gained `body?` and `headers?`, the second with `draft.forward`'s contract, so a draft made in a compose wizard is written in one call.
A `draft.list` row gained `bcc`, the file's `bcc:` field, `null` when it is empty; the row is pinned at eleven keys in `tests/daemon_draft_slice.rs`, and `mp draft list` reads it not.
`DraftCreated` gained `subject`, the one the file was written with, so a client names the new draft without reading it; `crates/mp-protocol/fixtures/draft.create_from_message.response.json` carries it.
On the client side, `mp_client::session` stopped flattening a refusal into its text: the error a blocking call answers wraps `mp_client::session::Refused`, read with `mp_client::session::refusal`, so a `-32010`'s `draft.invalid` payload reaches the caller; the text is the one it always was.
`SendOutcome.message_id` is filled for `send.draft` and `send.approved`, where it was `""`: the `Message-ID` the build minted, the one the outbox row carries; it stays `""` only for a batch entry that failed before a message was built.
`signature.list` `{account}` -> `{account, names, default}` is the first method of the `signature.*` family, a query, and the capability list grew by its name; the desktop asks for it at the handshake, so a daemon without it is a version mismatch.
`draft.attachments` `{account, id|selector}`, `draft.attach` `{account, id|selector, path}` and `draft.detach` `{account, id|selector, index}` answer `mp_protocol::draft::DraftAttachments`, the list read, appended to or shortened by one entry, so a client no longer rewrites a draft's frontmatter behind the daemon's back; the capability list grew by the three names.

#0138 added `message.list_stream`, one client-scoped operation, and `message.rows`, a fourth notification method, all additive; no field was renamed, none was dropped, and no command's output moved.
`message.list_stream` `{account, mailbox}` -> `{operation_id, account, mailbox, total}` streams one whole mailbox to the calling connection as `message.rows` chunks of `{offset, operation_id, rows}`, each at most 1 MiB of rows, and settles with `{account, mailbox, total}`; a row too large for any frame fails it with `frame_too_large` inside the finished event.
The types are `mp_protocol::listing::MessageListStreamStarted` and `MessageRowsChunk` with the constants `METHOD_MESSAGE_LIST_STREAM` and `mp_protocol::METHOD_MESSAGE_ROWS`, and the fixtures are `crates/mp-protocol/fixtures/message.list_stream.{request,response}.json` and `notification.message_rows.json`.
`message.list` is unchanged, `limit: null` included, which keeps its cap and is now the small-mailbox path.
It is declared in `MESSAGE_STREAM_METHOD_SPECS`, an array of its own for the reason `MESSAGE_HTML_METHOD_SPECS` is one, and the capability list grew by its name.

PERSO-131 added two members to `message.search_server`'s settle, additively; no field was renamed, none was dropped, and no command's output moved.
`coverage` is `"server"` or `"local"` and `local_terms` names the terms the store answered, today `has:attachment` on a plain IMAP server, with the semantics of `mp mail search --json`'s two fields (PERSO-122); both are `default` on the way in, so a settle from a daemon that predates them reads as a search the server answered whole.
The settle is typed for the first time, as `mp_protocol::listing::ServerSearchSettled` with `SearchCoverage` and `UnreachableMailbox`, whose TypeScript bindings the desktop reads; the shape it carried before is unchanged.
No fixture pinned the settle and none was added, since the success path needs a server; the key list in `tests/daemon_server_leg_slice.rs` is seven names.

PERSO-214 added `local_mailboxes` to `message.search_server`'s settle, additively: `[{mailbox, reason}]`, the mailboxes the store searched because the server refused the search for its charset (`NO [BADCHARSET]`), typed as `mp_protocol::listing::LocalMailbox`.
It is `default` on the way in, so a settle from a daemon that predates it reads as one where the server searched every mailbox; such a mailbox now counts toward `coverage: "local"` and is no longer listed in `unreachable`.
`mp mail search --json` gained the same `local_mailboxes` member.

PERSO-136 added `draft.html`, one query, additively; no field was renamed, none was dropped, and no command's output moved.
`draft.html` `{account, id|selector}` -> `{account, id, selector, html, bytes}` answers the `text/html` part `send.draft` would send for a draft, hardened for a browser, so a client previews a draft before sending it; its shape is in [the family's section](#the-draft-family).
The type is `mp_protocol::draft::DraftHtml` with the constant `METHOD_DRAFT_HTML`, the fixtures are `crates/mp-protocol/fixtures/draft.html.{request,response}.json`, and the capability list grew by its name.

#0142 (PERSO-138) added `message.list_conversations`, one client-scoped operation, `message.conversations`, a fifth notification method, two optional parameters of `message.thread` and one optional member of its row, all additive; no field was renamed, none was dropped, and no command's output moved.
`message.list_conversations` `{account, mailbox}` -> `{operation_id, account, mailbox, total}` streams one mailbox as conversation rows in `message.conversations` chunks of `{offset, operation_id, rows}` and settles with `{account, mailbox, total}`, `total` counting conversations; its shape is in [The conversation listing](#the-conversation-listing).
`message.thread` gained `prefer_mailbox` and `include_drafts`, and `ThreadMessage` gained `draft_id`, present on a draft member only, so an answer without the two parameters is byte for byte the one before.
The types are `mp_protocol::listing::ConversationRow`, `ConversationRowsChunk` and `ConversationListing` with the constants `METHOD_MESSAGE_LIST_CONVERSATIONS` and `mp_protocol::METHOD_MESSAGE_CONVERSATIONS`, and the fixtures are `crates/mp-protocol/fixtures/message.list_conversations.{request,response}.json`, `notification.message_conversations.json` and `message.thread.drafts.{request,response}.json`.
It is declared in `MESSAGE_CONVERSATION_METHOD_SPECS`, an array of its own for the reason `MESSAGE_STREAM_METHOD_SPECS` is one, and the capability list grew by its name.

PERSO-179 added `own` to `ThreadMessage`, one member, additively; no field was renamed, none was dropped, and no command's output moved.
It is `default` on the way in, so a row from a daemon that predates it claims no member as the user's, and the fixtures `message.thread.response.json` and `message.thread.drafts.response.json` carry it.

PERSO-175 changed what `message.search_server`'s `limit` means and added two members to its settle and nine optional parameters, all additively on the wire; no field was renamed and none was dropped.
`limit` is the number of hits the whole search answers with rather than a budget split per mailbox with a floor of five: every mailbox is asked for its newest `limit` matches as stubs, the stubs are merged newest first and cut to `limit`, and only the survivors are downloaded.
`truncated` says more matched than the hits hold and `capped` says Microsoft Graph's 1000-result `$search` cap (`mp_protocol::listing::GRAPH_SEARCH_CAP`) stopped a mailbox; both are `default` on the way in, so a settle from an older daemon reads as an answer nobody cut.
The method took `message.search`'s field filters, `from`, `to`, `cc`, `subject`, `body_query`, `filename`, `has_attachment`, `after` and `before`, reads the query's `in:` when `mailboxes` is absent, and searches a mailbox name the account does not configure as a server folder instead of refusing it with `-32602`.
`mp mail search` without `--local` moved onto the method, so its output is now read off the settle: the per-mailbox failure lines print after the results from `unreachable`, and a Graph search that names no mailbox runs across every folder in one query, as `mp mail search` always did there, its hits carrying the configured mailbox they sit in or the folder's display name.
The key list in `tests/daemon_server_leg_slice.rs` is nine names.

The daemon leftovers (2026-10-22) added nine methods, three optional parameters, one answer member and two event kinds, and retired one method; no field of a shape that stayed was renamed or dropped.
`account.credentials` `{account?}` -> `{accounts: [{account, auth_method, smtp_password, imap_password, token, missing_scopes, rejected_logins}]}` is a query answering whether each password and token is stored, never a value; the types are `mp_protocol::account::{AccountCredentials, AccountCredential, TokenState, RejectedLogin}`.
`config.probe` `{account, check, password?}` -> `{ok, mailboxes?}` or `{ok: false, error}` is a query that dials a candidate account for the setup wizards; `config.init` gained `replace`, and `config.oauth2_login` gained `candidate`.
`signature.read`, `signature.create`, `signature.rename`, `signature.delete` and `signature.set_default` complete the `signature.*` family, with `mp_protocol::signature::SignatureFile`; the watcher publishes `signature.removed` `{name}` (`mp_protocol::events::SignatureRemoved`) for a signature file deleted or renamed away.
`contact.vcard_draft` `{account, name, address, display_name}` -> `{draft, vcf}` (`mp_protocol::contact::VcardDraft`) is a command; `contact.search` gained `rebuild`, `null` or the `mp_protocol::contact::RefusedRebuild` of a build the cache guard refused; and every write of a contact index publishes `contact.changed` `{account, contacts}` (`mp_protocol::events::ContactChanged`).
`message.list_server`, `mp fetch`'s one-mailbox query, was retired with the command as a duplicate of `mp mail search --mailbox` on `message.search_server`; a client that still calls it gets `-32601`, and the capability list lost its name.
The capability list grew by the new names, which is the derivation working rather than a change to it.

#0141 (PERSO-119) added two members to a mailbox row, five to a `mailbox.list_server` row, two roles, `mailbox.list`'s optional `ignored` and the `drafts`, `trash`, `junk` and `overrides` keys of a `config.init` or `config.add_account` account's `mailboxes`, all additively; no field was renamed, none was dropped, and no method was added.
`MailboxRow` gained `server`, the folder's server name, and `policy`, `mp_protocol::state::FolderPolicy` (`sync`, `status-only` or `ignore`), both `default` on the way in, so a row from an older daemon reads as a synced mailbox with no server name; the bootstrap snapshot's `mailboxes` rows carry the same two members.
`role` may now be `trash` or `junk`, which a client that does not know them reads as `other`.
`mailbox.list_server` rows gained `label`, `role`, `policy`, `key` and `reason`, and its Graph answer lists the whole folder tree with `Parent/Child` names rather than the top level.
`sync.quick`, `sync.full`, a hook's `mailbox`, `message.list`, `message.search`, the move destination and `message.fetch` accept any folder the server lists, not only a configured one; `mp mailbox list` prints each folder's policy and role.

The daemon leftovers' TUI follow-up (2026-10-22) added two members and one write, additively; no field was renamed or dropped and no method was added.
A `contact.search` and `contact.stats` row carries `first_seen` and `last_seen`, the RFC 3339 timestamps of the first and the latest message the address appeared in, which the TUI's detail pane shows and its local ranking of a typed query reads.
`draft.create` records a `signature` it was asked for, and not dropped by `no_signature`, in the draft's `signature:` frontmatter, which is what the TUI wrote when its compose wizard wrote the file itself.

The header edit (2026-10-23) added `draft.set_headers`, one command, additively; no field was renamed, none was dropped, and no command's output moved.
`draft.set_headers` `{account, id|selector, headers?, splice_signature?, no_signature?, signature?}` -> `DraftLocation` rewrites the fields of `{to?, cc?, bcc?, subject?}` it names and re-splices the signature block when asked; its shape is in [the family's section](#the-draft-family).
It replaces the TUI's `ce` and the desktop's recipients dialog writing the file in the client; the constant is `mp_protocol::draft::METHOD_DRAFT_SET_HEADERS`, the desktop asks for it at the handshake, and the capability list grew by its name.

#0143 (the server drafts mirror) added two optional frontmatter keys and one optional member, additively; no field was renamed, none was dropped, and no method was added.
A draft row of the snapshot, a `draft.changed` payload and a `draft.list` row gained `server`, `mp_protocol::state::DraftServer` `{state, synced_at}` with `state` a `DraftSyncState` (`local`, `pending`, `synced`, `conflict`, `failed`); it is absent until the account's runtime has read its mirror state, so a row from an older daemon, or from an account whose runtime has not come up, decodes as before.
A draft file may carry `server_message_id`, the `Message-ID` of its server copies, and `conflict_of`, the id of the draft a conflict copy was split from; both are optional, and a draft without them parses unchanged.
The bootstrap fixture's round-trip snapshot carries a `server` member; the committed fixture's draft row still predates it and decodes with none.

PERSO-395 (the promotion of a conflict copy whose draft went) added one optional frontmatter key, additively: `replaces`, the id of the draft a promoted conflict copy took the place of; a draft without it parses unchanged.

PERSO-395 (settling a conflict by hand) added `draft.resolve`, one command, additively; no field was renamed, none was dropped, and no command's output moved.
`draft.resolve` `{account, id|selector, keep}` -> `DraftResolved` `{account, id, selector, path, kept, dropped}` takes a conflict copy, or a draft with exactly one conflict copy, and `keep` is `local` or `server`.
`keep: "server"` retires the conflict copy to `drafts/.retired/` and leaves the draft; `keep: "local"` retires the draft, queues the delete of its server copy as `draft.discard` does, and makes the conflict copy a draft under its own id at the draft's file name, which the next drain pushes.
`id` is the draft that stays and `dropped` the id of the file retired, or null when none was: `keep: "local"` on a copy whose draft is gone only promotes the copy; the answer names both drafts as changed resources.
A draft with no conflict copy is refused with `-32602` and "`<selector>` is not in conflict", as is a draft with several copies (each copy is resolved on its own), `keep: "server"` on a copy whose draft is gone, either `keep` while the outbox holds the copy mid-send, `keep: "local"` while it holds the draft mid-send, and either `keep` while the draft's file does not parse; an id that names no draft is refused as `draft.discard` refuses one.

PERSO-200 (the server calendar, phase 1) added five methods, one lifecycle kind and one member, all additively; no field was renamed, none was dropped, and no command's output moved.
`calendar.list`, `calendar.view` and `event.get` are queries, `calendar.set_visibility` a command and `event.respond` an operation, with the shapes of [The server calendar](#the-server-calendar) and the types of `mp_protocol::calendar`; `calendar.changed` `{account}` (`mp_protocol::calendar::CalendarChanged`) is the lifecycle kind, and `message.invite` gained `event_id` on an account with a calendar backend.
`calendar.rebuild` on an account with a backend also resyncs its server cache and reports it under the new `server` member; on any other account it is unchanged, and so is `calendar.rsvp`.
It also removed `calendar.events`, the one-account iMIP agenda, once neither the TUI nor the desktop called it: `calendar.view` answers the same invitations as the events of each account's `imip` calendar.
The capability list lost the name and the desktop no longer requires it, so a client that still calls it is answered `-32601`.
The fixtures of the `event.*` family are named `event.<method>.request.json` and `.response.json`, which the fixture suite reads as a call and its answer before it reads the `event.` prefix as a bare envelope.

PERSO-255 (the server calendar, phase 2) added `event.create`, an operation, with the types `EventCreateParams`, `EventInputParams`, `EventAttendeeInput`, `EventCreateStarted` and `EventWriteResult`, additively; `calendar.list` rows list `write` in `features` on a Graph calendar and `online-meeting` on one that offers Teams, and the capability list carries the name.

PERSO-255 (the server calendar, phase 2, slice 4) added `event.update`, `event.cancel` and `event.delete`, three operations, with the types `EventPatchParams`, `EventUpdateParams`, `EventUpdateResult`, `EventCancelParams`, `EventCancelResult`, `EventDeleteParams` and `EventDeleteResult`, additively; the capability list carries the three names, and the desktop app requires them at the handshake.

PERSO-255 (the calendar reminders, phase 2) added three methods, two lifecycle kinds, one feature and one member of the `state.bootstrap` result, all additively; no field was renamed, none was dropped, and no command's output moved.
`calendar.reminders` is a query and `calendar.dismiss_reminder` and `calendar.snooze_reminder` are commands, with the shapes of [The calendar reminders](#the-calendar-reminders) and the types of `mp_protocol::reminder`; `calendar.reminder` and `calendar.reminders_changed` are the lifecycle kinds.
A Graph calendar's `features` list `server-reminders`, and the desktop app requires the three methods at the handshake.
`state.bootstrap` answers `connection`, the id of the calling connection, which a reminder's `presenter_connection` names so that one client notifies; a client of an older daemon reads it as `0`, no connection, and notifies nothing.

PERSO-255 (recurrence and scopes, phase 2, slice 5) added `recurrence` to `EventInputParams` and `EventPatchParams`, `scope` to `EventUpdateParams`, `EventCancelParams` and `EventDeleteParams` and to their results, and series masters to `event.get`'s answers, all additively; an occurrence's change that named no scope was refused before and still is, now with the sentence that asks for one, and the desktop app requires `event.get` at the handshake.

PERSO-255 (free/busy, phase 2) added `calendar.freebusy`, one client-scoped operation, with the types `CalendarFreeBusyParams`, `CalendarFreeBusyResult`, `CalendarSchedule` and `CalendarScheduleItem`, all additively; no field was renamed, none was dropped, and no command's output moved.
A Graph calendar's `features` list `free-busy`, and the desktop app requires the method at the handshake.

PERSO-204 added `occurrence` to `EventCancelParams` and `refused`, `queued` and `parked` to `EventUpdateResult` and `EventCancelResult`, optionally and additively (a `refused` recipient is one refused for good; a deferred or parked one, which an older daemon listed under `refused`, is under `queued` or `parked`, which a client that ignores them does not show), and taught `event.update` and `event.cancel` an invitation mail the account organised (`imip:<row_id>`), which both refused with `-32602` before; no field was renamed or dropped, no method was added, and a server event's change is unchanged.

PERSO-272 added `version`, the hex SHA-256 of the draft file's bytes, to the `draft.changed` payload (`mp_protocol::events::DraftChanged`), optional and additively; a snapshot draft row and a `draft.list` row do not carry it, no field was renamed or dropped, and no method was added.

PERSO-273 (search order) added an optional `order` parameter to `message.search` and `message.search_server`, `mp_protocol::listing::SearchOrder` (`newest`, `oldest`, `relevance`), a `seq` member to the `message.server_hit` payload (`ServerSearchHitEvent`), `order` to `message.search`'s answer and `order` and `hit_order` to `ServerSearchSettled`, all additively; no field was renamed or dropped.
One behaviour moved: a `message.search` that names no order answers newest first, where it answered best match first, so `mp mail search --local`, the TUI's local pass and the desktop's local search list the newest hits first and the limit keeps the newest; `--sort relevance` is the old order.

PERSO-261 added the `sender.*` family, three methods, and one lifecycle kind, all additively; no field was renamed, none was dropped, and no command's output moved.
`sender.block` and `sender.unblock` are commands and `sender.list` a query, with the shapes of [the family's section](#the-sender-family) and the types of `mp_protocol::sender`; `sender.blocklist_changed` `{entries}` is the lifecycle kind.
The fixtures are `crates/mp-protocol/fixtures/sender.{block,unblock,list}.{request,response}.json` and `notification.sender_blocklist_changed.json`, and the capability list grew by the three names.

PERSO-222 added `message.attachments`, one query, additively; no field was renamed, none was dropped, and `message.get`'s `attachments` keep their stored order.
`message.attachments` `{account, row_id|id|selector, mailbox?}` or `{account, hit}` -> `{account, selector, attachments: [{part, name, size, inline}]}` lists a message's parts in reading order with the `part` `message.materialise_attachment` takes on each ([The attachment listing](#the-attachment-listing)); the types are `mp_protocol::attachment::{MessageAttachments, MessageAttachment}`, the fixtures `crates/mp-protocol/fixtures/message.attachments.{request,response}.json`, and the capability list grew by its name.

PERSO-215 added two members to a `draft.attachments`, `draft.attach` and `draft.detach` entry (`mp_protocol::draft::DraftAttachment`), additively: `folder`, whether the entry names a folder, and `files`, the files its send attaches, the entry's own file or a folder's regular files directly inside it, sorted, dotfiles skipped, none when nothing is there to send.
Both default when absent, so an older daemon's answer decodes with no folder and no files; the TUI's `o` and the desktop's `to` open these files rather than resolving an entry themselves.

PERSO-221 added `connections` to the `daemon.status` result, one member, optional and additive: every bootstrapped connection's outbound event queue as `mp_protocol::daemon::ConnectionQueue` `{connection, client, events, bytes, overflowed}`, which a client of an older daemon reads as absent.
The fixtures are `crates/mp-protocol/fixtures/daemon.status.{request,response}.json`; no field was renamed, none was dropped, `mp daemon status --json` gained the key (`[]` when nothing answers), and the human-readable block gains a `backlog:` line only for a connection whose queue holds events or has overflowed.

PERSO-223 added a second `operation.progress` report per draft to `send.approved`, phase `draft_done`, after the phase `draft` report it already sent, and one optional member to `Progress`, `outcome`, which that report fills with the draft's `SendOutcome` and every other report leaves absent; no field was renamed or dropped, `message` is null on the new report, and the settled `ApprovedOutcome` is the one it was.
`mp draft send-approved` prints each draft's line as it settles instead of all of them at the end, with the same bytes, the same summary and the same exit code.

PERSO-306 dropped `new_inbox_mail` from the `sync.completed` payload (`mp_protocol::events::SyncCompleted`) and from the `sync.quick` and `sync.full` answers, which are `{blocked, outcome}` now; no client read either since PERSO-186 moved the new-mail notification onto `mail.arrived`.
A client that predates PERSO-186 decoded the field as `default` and read the answer's list as `[]` when absent, so against this daemon it decodes every tick and every answer and raises no new-mail notification; a client of this build ignores the list an older daemon still sends.
`crates/mp-protocol/fixtures/notification.sync_completed.json` lost the member, `tests/daemon_sync_outcome.rs`'s payload key list is thirteen names and pins the fixture too, and the regenerated `SyncCompleted.ts` has no `new_inbox_mail`.
No method was added or renamed, and no command's output moved.

The voice snapshots added `body` to `draft.reply` and `draft.forward`, optional and additively, with `draft.create`'s contract: the text a caller wrote before the draft existed, placed above the signature and the quote; no field was renamed or dropped, no method was added, and a call without it writes the draft it wrote before.

PERSO-315 added the `note.*` family, ten methods, one lifecycle kind and one member of two rows, all additively; no field was renamed, none was dropped, and no command's output moved.
`note.clear`, `note.clear_done`, `note.done`, `note.handoff`, `note.set` and `note.set_many` are commands and `note.export`, `note.get` and `note.list` queries, with the shapes of [the family's section](#the-note-family) and the types of `mp_protocol::note`; `note.changed` `{notes}` is the lifecycle kind.
A `message.list` row (`MessageListRow`, and with it the streamed rows, a conversation's `latest` and a `message.search` hit) and a `draft.list` row (`DraftEntry`) gained `note`, the state of the note on the mail, absent when it has none, so a row from an older daemon decodes as one with no note.
A `Note` names its mail by `account` with `message_id` or `draft_id`, and its `selector` is decided at every answer.
A conversation row (`ConversationRow`) gained `note`, the most pressing state among its members' notes, and a `message.thread` member (`ThreadMessage`) gained `note`, both absent when there is none.
The fixtures are `crates/mp-protocol/fixtures/note.{set,set_many,list,get,done,clear,clear_done,export,handoff}.{request,response}.json` and `notification.note_changed.json`, and the capability list grew by the ten names.

PERSO-256 added one value, additively: `mp_protocol::account::RejectedLogin` gained `ews`, the last of its four, for the Exchange Web Services login of an EWS calendar, which `account.credentials`' `rejected_logins` lists after the three mail logins; a client that names the first refused login names `ews` only when no mail login is refused, and the `calendar:<name>` health check carries its sentence.
The TypeScript binding `clients/desktop/src/protocol/generated/RejectedLogin.ts` moved with it.

PERSO-256 also added two members to a `config.get` account, additively: `calendar_backend`, as the file writes it or `null`, and `ews`, the `[accounts.ews]` table or `null`; no field was renamed or dropped, and `tests/daemon_config.rs` pins the account at twelve keys.
`mp config show`, which renders `config.get`, had printed every EWS account as `calendar_backend = none (default)` without its `[ews]` lines, and prints both now; the desktop's `ConfigAccount` gained the two members (binding `gui/ConfigAccount.ts`, new `gui/ConfigEws.ts`) and its Settings card shows the Exchange login and the room calendars, as it shows a Graph account's app registration.
An edit to either now counts as an update of the account at a reload.

PERSO-210 added `deduped` to `send.outbox_retry`'s result (`mp_protocol::send::OutboxRetryOutcome`), one member, additively: of the `completed` rows, how many found their Sent copy already on the server by the Message-ID search, after an APPEND whose answer was lost, and filed none; it defaults to `0` when absent, so an older daemon's answer decodes as one that filed every copy.
It added `partial` beside it, additively and defaulting to `false`: whether the retried row is a `done` row that kept a note, a message some recipient never got, which a client cannot read off `state`, `done` for a row delivered to everyone too.
`completed` keeps its count and its doc says what it always counted, the rows the drain finished, every row of the account and not the retried one alone; `mp outbox retry` prints `✓ N sent copy/copies already on the server, none filed again` for them instead of counting them as filed, the desktop says `N Sent copies filed, M already on the server` as counts and reads a `done` row as partly delivered only when `partial` says so, and the binding `OutboxRetryOutcome.ts` moved with it.

PERSO-210 also changed the spelling of one value: `moved_to.selector` in the `message.archive` and `message.move` results is the canonical selector, its Message-ID without angle brackets (`mp://work/archive/x@example.org`), as `message.delete`'s `selector`, a listed row's and every command's output spell it; it was the stored Message-ID with its brackets percent-encoded (`mp://work/archive/%3Cx@example.org%3E`).
`mp mail archive` and `mp mail move` print the new one.

PERSO-330 added `may_be_delivered` to a `send.outbox_list` row (`mp_protocol::send::OutboxRow`), one member, additively: whether `send.outbox_retry` of the `failed` row may deliver the message a second time, because a recipient a retry re-sends to got no verdict (a submission deadline, a connection lost mid-conversation, a send the daemon died inside) and no search runs before the SMTP re-send.
It is `false` for a row every recipient refused, for one whose outstanding recipients the transport never reached (the lookup, the connect or the TLS handshake failed, recorded in the stored envelope as `unsent:` lines an older build skips), and for every row not `failed`; a row parked by an older build reads `true`.
A row from an older daemon, which carries no member, decodes as `true`, so a client warns as it did; `mp outbox retry` prints its one-line warning and the desktop's retry confirmation its warning only when it is `true`, where both read the row's reason before.
The binding `clients/desktop/src/protocol/generated/OutboxRow.ts` moved with it; no field was renamed or dropped, and no method was added.

PERSO-330 also added `nothing_sent` to a recipient's outcome (`mp_protocol::send::RecipientOutcome`, in `SendOutcome.recipients` and in the `refused`, `queued` and `parked` lists of `EventUpdateResult` and `EventCancelResult`), one member, additively: whether the transport never reached the server for that recipient (the lookup, the connect or the TLS handshake failed), so nothing was sent to them.
A `parked` recipient so marked is one the outbox parked though it cannot hold the message, and `mp event update` and `mp event cancel`, the TUI's status line and the desktop's notice say it never reached the server and nothing was sent, where they said it got no verdict and may have it; an `event.update` or `event.cancel` whose change reached no attendee and got no verdict for none fails saying it never reached the server and nothing was sent.
The member is sent only when `true`, so every other recipient keeps its shape; a recipient from an older daemon, which carries no member, decodes as `false` and is worded as before; the binding `clients/desktop/src/protocol/generated/RecipientOutcome.ts` moved with it, and no field was renamed or dropped.

PERSO-330 then made the outbox send such a message again on its own: a pass that reached no server for any recipient it still owes leaves its row `pending_send`, and the drains retry it under the outbox's backoff until 24 hours (`mp_protocol::send::UNREACHED_RETRY_HOURS`) after it was queued, then park it as `failed` (`docs/daemon-operations.md`, "Sends the outbox retries on its own").
It added three members to a `send.outbox_list` row (`mp_protocol::send::OutboxRow`), additively: `retry_at` and `retry_until`, unix timestamps present together on a row the drains retry, when its backoff ends and when the retries stop, and `retry_stopped`, sent only when `true`, on a `failed` row the drains parked once its day was over; `send.outbox_retry` sends that row with `may_be_delivered` false.
It added `retry_until` to `SendOutcome`, additively and only on a send the outbox retries, which `mp draft send`, `mp draft send-approved`, the TUI's status line after a send and the desktop's notice (a batch's row included) word as not sent yet, with until when, rather than as a failure; `mp draft send` still exits non-zero for it, `Not sent yet to any of the N recipient(s); it waits in the outbox`, and its row counts as `failed` in `ApprovedOutcome`, since nobody has it yet.
`mp outbox list` shows a retrying row as `retrying` with `retrying on its own, next try after <minute>, until <minute>, 24 hours after it was queued`, and a stopped one as `failed` with `stopped retrying 24 hours after it was queued without reaching the server, so nothing was sent: mp outbox retry <id> sends it`; the desktop's outbox shows the first as Retrying and the second as Failed with the same notes, and the TUI and the desktop each say a stopped row once, reading the listing on an `outbox:<account>` invalidation, which the daemon now publishes whenever a pass moved the account's outbox counts, and on a bootstrap whose snapshot counts a failed row in the account's outbox, for a row parked while no client ran.
An older daemon sends none of the four, so a client reads its rows and sends as before; the bindings `OutboxRow.ts` and `SendOutcome.ts` moved with them, and no field was renamed or dropped.

The `sync.quick` and `sync.full` answers gained `joined` (`{limit: N}`), additively and only on a pass that joined a tick already running that takes fewer messages per mailbox than it asked for; no field was renamed or dropped, and a client that ignores it reads the pass as it did.

PERSO-308 added two members to a `send.outbox_list` row (`mp_protocol::send::OutboxRow`), additively.
`discarded` says the user discarded the row already: it is listed again only because its copy was given up or a store rebuild parked it in `failed`, it is never sent again, and `send.outbox_retry` of it is `-32602`; the desktop shows no Retry on it and its discard confirmation says the discard removes it, and `mp outbox list` indents `discarded already: never sent again; discard it to remove it` under it, while `mp outbox retry` no longer prints its second-delivery warning before the refusal.
`discard_keeps_version` says a `send.outbox_discard` of the row would keep the invitation version it carries, as the discard decides it from the row's bytes (an iMIP `REQUEST` or `CANCEL` some recipient may hold, on a row not discarded already); the desktop's discard confirmation of such a `sent_pending_append` row says its version stays on the agenda and its copy still goes to Sent, where it said the discard gives up that copy, and `mp outbox discard` of such a row says the same where it said its bytes are released.
Both decode as `false` from an older daemon, so a client reads its rows as before; the binding `clients/desktop/src/protocol/generated/OutboxRow.ts` moved with them, and no field was renamed or dropped.

PERSO-339 added `calendar_only` to an `account.list` entry, one member, additively: whether the account's one server is its calendar's, so its pass is the calendar sync alone and a cancel only stops the client waiting.
The desktop reads it to say, as `mp sync` and the TUI do, that it stopped waiting and the calendar sync finishes in the daemon; an entry from an older daemon decodes as `false`, and no field was renamed or dropped.

PERSO-257 added one value, additively: `mp_protocol::account::RejectedLogin` gained `caldav`, the last of its five, for the login of a CalDAV calendar, which `account.credentials`' `rejected_logins` lists after `ews`; a client that names the first refused login names `caldav` only when no other login is refused, and the `calendar:<name>` health check carries its sentence.
The TypeScript binding `clients/desktop/src/protocol/generated/RejectedLogin.ts` moved with it.

PERSO-257 added one member to a `config.get` account, additively: `caldav`, the `[accounts.caldav]` table or `null`; no field was renamed or dropped, and `tests/daemon_config.rs` pins the account at thirteen keys.
`mp config show` prints a CalDAV account's `[caldav]` lines, or the field its table lacks; the desktop's `ConfigAccount` gained the member (binding `gui/ConfigAccount.ts`, new `gui/ConfigCaldav.ts`) and its Settings card shows the CalDAV login.
An edit to it counts as an update of the account at a reload.

PERSO-386 added `remote_images` to two answers, one member each, additively: `message.html` (`mp_protocol::rendition::MessageHtml`) and `draft.html` (`mp_protocol::draft::DraftHtml`) name the `[reader] remote_images` policy their rendition was written under, read from the snapshot that wrote its tag.
An answer from an older daemon decodes as `false`, the strict policy, and no field was renamed or dropped; the TypeScript bindings `MessageHtml.ts` and `DraftHtml.ts` moved with it.

The CLI performance pass added two parameters to `mailbox.list`, additively: `messages` (`{limit}`) asks for the listings of the account's mailboxes in the same answer, under a new member `listings`, and `mailbox`, read only beside it, narrows them to one mailbox ([`mailbox.list`](#read-only-methods) above).
A request without `messages` is answered as before; an older daemon ignores both and answers the hierarchy, which `mp mail list` completes with a `message.list` per mailbox as it always did; no field was renamed or dropped, and no method was added.

The conversation-attachment fix added `has_attachments` to a `message.thread` member (`mp_protocol::listing::ThreadMessage`), one member, additively: the member's own attachment mark, so a client draws the clip on the message that holds the file rather than on the expanded conversation's header.
A member from an older daemon decodes as `false`, and no field was renamed or dropped; the binding `ThreadMessage.ts` moved with it.

PERSO-443 made a note free text only, which drops a method and three members: `note.presets` is gone, and with it its capability name, its fixtures and `mp_protocol::note::{NotePreset, NotePresets}`; a `Note` and the params of `note.set` and `note.set_many` lost `preset`, and `text` is required; `message.get` lost `note_label`.
A client from before it that still sends `preset` is refused for a parameter the method does not take, and one that requires `note.presets` fails the handshake with `capability_missing`; the CLI, the TUI and the desktop app ship with the daemon and moved with it, and the bindings `Note.ts`, `NoteSetParams.ts` and `NoteSetManyParams.ts` with them.
