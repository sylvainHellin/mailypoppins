# Daemon operations

How to start, inspect, stop and recover the local daemon, and what it leaves on disk while it runs.
The wire contract is [daemon-protocol.md](daemon-protocol.md); this file is the operator's half of it.

Everything here ships in every build: P4-U1 removed the `daemon` cargo feature, so `cargo install --path .` and a plain `cargo build` both contain the daemon and `--features daemon` no longer exists.
`mp daemon` and `mp account` are listed in `mp --help`, which `tests/daemon_read_only_methods.rs` asserts and `tests/cli_help_snapshot.rs` pins; only the debug `--daemon` flag of `mp account list` stays hidden.

## The lifecycle commands

`mp daemon run` is foreground mode and the only one that becomes a daemon.
It never connects to another daemon.
The startup order is load-bearing: logging is already up from `main`, then the start lock, then the `MIG-04` legacy config-directory move, then the config load, then `<data_dir>/runtime` at mode 0700, then the socket probe, then the bind, then `daemon.pid` and `daemon.json`, then serve.
`--foreground-logs` echoes the lifecycle lines to stderr as well as to the log directory.
A missing `config.toml` is not a startup failure: the daemon serves zero accounts and reports `config_status.state` as `absent` in the handshake until one is written, and an unparseable one reports `invalid` and the first problem.

`mp daemon start` spawns a detached `mp daemon run`, returns once it answers, and prints `✓ daemon started (pid N)`; against a daemon that already answers it spawns nothing and prints `✓ daemon already running (pid N)`.
It takes the start lock and holds it across both the spawn and the readiness wait, because releasing it at spawn time would let a second starter see a socket inode that no daemon has bound yet and spawn a second daemon.
The child is told the lock is already held through `MAILYPOPPINS_DAEMON_START_LOCK_HELD=1` and skips the acquisition.
A starter that finds a daemon already answering returns 0 without spawning; one that loses the lock race waits for the winner's daemon instead of starting its own.
Readiness is a real `daemon.status` round trip over the socket rather than the existence of a file, polled every 25 ms until `--timeout-secs` (default 10), the answer window.
Past the window a socket that accepts the connect is a daemon that is bound and alive and not answering yet, so the wait goes on up to `STARTUP_CEILING` (120 s, or the window when that is longer) and prints `daemon is up and not answering yet, waiting up to 120s` on stderr once.
The daemon answers before it opens any account's store (PERSO-109), so `start` does not wait for the stores: each account is `opening` until its runtime has opened its store, which runs the file's integrity check on the first open (about 10 s for a 1.6 GB store), and turns `ready` on its own.
A socket that refuses the connect, a file a dead daemon left behind included, is no daemon at all, and the start exits 4 at the end of the window; a bound daemon that has not answered by the ceiling is exit 4 with a message naming the ceiling.
A start that finds a daemon bound and not answering yet waits for it the same way instead of spawning a second one, which would only find the socket taken.
A daemon whose `daemon.status` answers `stopping: true` has accepted a stop and refuses every handshake, so it is not counted as running: the start waits up to the answer window for nothing to listen on the socket, then starts the next daemon, and exits 4 when the stopping one is still there at the end of the window (PERSO-176).
The child is spawned through `setsid` with its stdio in the daemon log, so closing the launching terminal does not take it down.
With a login service installed for this data directory, the start goes through the service manager instead; see [Starting under the login service](#starting-under-the-login-service).

`mp daemon status` reports whether a daemon answers against this data directory.
It prints the instance id, the application version, the protocol range, the pid, the start time and both directories, plus one line per account the daemon reports.
A `backlog:` line follows for each client that is behind, one whose event queue holds events or has overflowed (PERSO-221), naming its connection, its kind and what is queued; a client that keeps up drains its queue within a frame, so a healthy daemon prints no such line, and `--json` lists every bootstrapped connection under `connections`.
`--json` prints the same fields as one object with a leading `"running"`, and the key set never changes with the answer, so a client branches on `running` alone rather than on which fields exist.
The round trip carries no `initialize`, which is what lets `status` describe a daemon whose protocol range this build cannot negotiate.

`mp daemon stop` asks the running daemon to shut down, waits for its report, and then waits until it is really gone, up to `--timeout-secs` (default 10).
Really gone is the socket removed, nothing answering it, and the process exited, since the daemon unlinks its socket before its process ends; a zombie waiting for its parent to reap it counts as exited.
`--grace-secs <N>` is how long the daemon may spend settling work that is already running; absent, the daemon applies its own default of 10 seconds, and `0` waits for nothing.
The two are counted one after the other: `--timeout-secs` starts when the daemon says it has finished, so a long grace cannot make the command give up on a daemon doing exactly what it was asked.

A clean stop prints `✓ daemon stopped` and nothing else.
A stop the grace did not cover names what it cut short, one line each, under a warning sign rather than a cross, since the stop worked:

```
⚠ daemon stopped, 2 operations did not settle within 5s
  sync.full (3b91c07d5e8f42a6b1c4d09e7f2a5638)
  message.move (a17f4e02c9b84d31856c0fa2b7e91d44)
```

Either way the exit code is **0**: the daemon stopped, which is what was asked.
A nonzero code would make `mp daemon restart` refuse to start the replacement, and would turn "a sync was still running" into a failure of the command that succeeded.

The sync a stop cut short is the one that fails: every client hears `daemon.shutting_down` before the grace starts, so a pass of its own that then ends cancelled, failed or with the connection ends on "Sync of <account> cut short by the daemon stopping: what it already ingested stays, and the next sync goes on from there" (`mp_client::format::sync_cut_by_shutdown_line`), in `mp sync`, the TUI and the desktop alike.
`mp sync` prints it on stderr, asks the stopping daemon nothing more, syncs no account after it and exits 1.
A pass that joined a tick already running is a live operation like any other, so the stop counts and names it; one that already settled when the stop came is not live, and its client prints the outcome it settled with.

When the socket answered a moment ago but the `daemon.stop` call does not, the daemon is wedged rather than absent, so the command falls back to `SIGTERM` on the pid in `daemon.json`; that path prints the clean line, because nothing told it otherwise.
With nothing running it exits 0, and it sweeps a stale socket on the way out, because a stop is exactly when a user expects that tidying.

`mp daemon restart` stops whatever runs, waits for the old pid to disappear (up to 10 s), and then starts this executable's daemon.
The wait is not decoration: a new daemon binding before the old one's cleanup runs would have its own socket unlinked by its predecessor.
It takes `stop`'s `--grace-secs <N>` for its stop and `start`'s `--timeout-secs <N>` (default 10, with the same ceiling) for its start, and prints the stop's line followed by the start's `✓ daemon started (pid N)`, so a successful restart reads as one.
Under an installed login service it is the service manager that brings the daemon back, through its restart rather than its start ("Starting under the login service" below).

## On-demand start, and the no-daemon list

A normal `mp` run that needs the daemon and finds nothing listening starts one itself.
It goes through the same routine `mp daemon start` uses, so the start lock that makes two racing clients produce one daemon, the sweep of a socket a crash left behind, the `current_exe()` spawn into its own session with its stdio in the daemon log, and the early failure on a child that died are all the same code.
The daemon it produces outlives the client that wanted it, which is the whole point.
Where this `mp`'s login service is installed, the start is the service manager's, exactly as `mp daemon start`'s is (see "Starting under the login service"), and its notes and the command it ran go to the log only; a daemon the client spawned beside the service would hold the socket and leave the service crash-looping against it (PERSO-219).

The bound on the whole sequence is 5 s: the readiness wait first, then a connect retry that backs off from 25 ms to 400 ms until the same deadline.
One budget rather than two, so the worst case a user waits for a daemon that never binds is that number and not some multiple of it.
The readiness wait is `mp daemon start`'s with the budget as its answer window, so a daemon that has bound its socket and is not answering yet is waited for up to the 120 s ceiling rather than killed at 5 s, and the wait prints nothing into the command's output.
When it expires, or when the spawn dies, the run exits 4 naming the socket, the daemon log and the literal `mp daemon run` to type by hand.
A daemon that served the command and went away before it finished, killed or restarted, also ends it with exit 4, under its own diagnostic: `✗ the mailypoppins daemon went away while this command ran: <what was cut off>`, the daemon log, and `next: run the command again`, or, for a command a second run would repeat the effect of, how to check what the first did: the `--transaction-id` rerun that creates an event at most once for `mp event create`, `mp sync` then `mp event show` (`mp outbox list` for an `imip:` event) for `mp event respond`, `mp event update` and `mp event cancel`, and `mp hooks list` for `mp hooks replay`; it names no `mp daemon run`, since after a restart a daemon is up again and the next command reaches it or starts one.
A daemon that refuses the handshake as shutting down (`-32009`) still holds the socket, so the client first waits for nothing to listen on it, up to the same budget, and then runs the on-demand start, which under a login service is the manager's restart (PERSO-176, see [Starting under the login service](#starting-under-the-login-service)); the window opens on its own on a profile, whose daemon stops a minute after its last client, and on the default profile after `mp daemon stop`, and the desktop app's connect does the same.
There is no fallback to answering in process: a command that quietly did the work locally would let the user believe the daemon did it.

Six commands never reach any of that, because each of them either *is* the lifecycle surface or answers from a compiled-in structure:

| command | why |
|---|---|
| `mp daemon *` | `mp daemon run` is the daemon; a `status` that auto-started one would always report one running |
| `mp util dump-keys` | the TUI key table is compiled in |
| `mp completions` | the script is generated from the compiled-in clap definition |
| `mp --help` | clap answers it and exits |
| `mp --version` | the same |
| `mp config path` | it prints where the file would be, and reads nothing |

`mp config init` and `mp config add-account` are deliberately **not** on that list.
The daemon owns configuration and secrets, so an init that wrote `config.toml` behind a running daemon's back would leave it describing a file that changed underneath it.

The policy is one pure function, `mailypoppins::daemon::client::needs_daemon(command, subcommand)`, taking the names as they are typed, so the list can be asserted without running anything.
The single door to the daemon is `mailypoppins::daemon::client::client_session()`; from P4-U4 on every migrated command goes through it and nothing else opens a connection.

## What routes today

Phase 4 is complete: every command a slice contracted routes, and P4-U15 deleted the direct engine path each one used, so there is no in-process fallback left to reach.
The table is what routes and through what:

| command | methods | slice |
|---|---|---|
| `mp mail show [--json] [--mailbox]` | `message.get` | P4-U4 |
| `mp mail list [--mailbox] [-n]` | `message.list` | P4-U4 |
| `mp util dump-mailbox --json [--mailbox ...]` | `message.list` with `projection: "envelope"` | P4-U4 |
| `mp mail search --local` | `message.search` | P4-U4 |
| `mp mail search [--mailbox] [filters]` | `message.search_server` | PERSO-175 |
| `mp draft new <name> [--to]... [--cc]... [--subject] [--body-file]` | `draft.create` | P4-U6 |
| `mp draft list [--status]` | `draft.list` | P4-U6 |
| `mp draft validate [selector]` | `draft.validate` | P4-U6 |
| `mp draft approve`, `mp draft unapprove` | `draft.path`, then `draft.approve` / `draft.demote` | P4-U6 |
| `mp draft path <selector>` | `draft.path` | P4-U6 |
| `mp draft edit <selector>` | `draft.path`, then `$EDITOR` in the client | P4-U6 |
| `mp draft reply [--all] [--mailbox] [--body-file]` | `draft.reply` | P4-U6 |
| `mp draft forward [--mailbox] [--body-file]` | `draft.forward` | P4-U6 |
| `mp <selector>` (the dry run) | `draft.preview` | P4-U6 |
| `mp mail archive <selector>... [--mailbox]` | `message.archive` | P4-U8 |
| `mp mail move <selector>... <mailbox> [--mailbox]` | `message.move` with `destination` | PERSO-235 |
| `mp mail delete <selector>... [--mailbox]` | `message.delete` | P4-U8 |
| `mp draft delete <selector>... [--force]` | `draft.discard` | P4-U8 |
| `mp draft delete --sent` | `draft.discard` with `sent: true` | P4-U8 |
| `mp attachment open <selector> [--mailbox]` | `message.attachments`, then `message.materialise_attachment` per part, opened in the client | P4-U8, PERSO-222 |
| `mp attachment save <selector> [-o dir] [--mailbox]` | `message.attachments`, then `message.materialise_attachment` and `message.release_handle` per part, written in the client | P4-U8, PERSO-222 |
| `mp sync [-n \| --full] [--mailbox ...] [--dry-run] [--all-accounts]` | one `sync.quick` per account, in configuration order, or one `sync.full` with `--full` | P4-U10 |
| `mp mailbox list` | `mailbox.list_server` | P4-U10 |
| `mp watch [--mailbox] [--timeout N]` | `sync.watch`, with the wait and the timeout in the client | P4-U10 |
| `mp draft send <selector> [-y]` | `draft.preview` for the echo and the preview, then `send.draft` | P4-U12 |
| `mp draft send-approved [-y] [--all-accounts]` | `draft.list` for the batch listing, then one `send.approved` per account, in configuration order, each draft's line rendered from the `SendOutcome` its `draft_done` progress carries, as it settles (PERSO-223) | P4-U12 |
| `mp outbox list` | `send.outbox_list` | P4-U12 |
| `mp outbox retry <id>` | `send.outbox_list`, then `send.outbox_retry` | P4-U12 |
| `mp outbox discard <id>` | `send.outbox_list`, then `send.outbox_discard` | P4-U12 |
| `mp contacts search [query] [-n] [--parsable] [--account]` | `contact.search` | P4-U14 |
| `mp contacts stats [--account]` | `contact.stats` | P4-U14 |
| `mp contacts rebuild [--account]` | one `contact.rebuild` per account, in configuration order | P4-U14 |
| `mp calendar rebuild [--account]` | one `calendar.rebuild` per account, in configuration order | P4-U14 |
| `mp calendar list [--account] [--json]` | `calendar.list` | PERSO-200 |
| `mp calendar view [agenda\|day\|week] [--on\|--from --to] [-A ...] [--calendar ...] [--hidden] [--zone] [--json]` | `calendar.view` over the days read in the client, then `calendar.list` for the calendar names | PERSO-200 |
| `mp calendar show\|hide <calendar> [--account]` | `calendar.set_visibility` | PERSO-200 |
| `mp calendar freebusy [--account] [--on\|--from --to] [--interval] [--zone] [<address>...] [--json]` | `calendar.freebusy` over the days read in the client | PERSO-255 |
| `mp event show <event> [--account] [--json]` | `event.get`, then `calendar.list` for the calendar name | PERSO-200 |
| `mp event respond <event> <accept\|tentative\|decline> [--comment] [--no-send-response] [--json]` | `event.respond` | PERSO-200 |
| `mp event create [--account] --summary --start [--end\|--duration] [--calendar] [--all-day] [--zone] [--location] [--body\|--body-file] [--to]... [--optional]... [--room]... [--teams] [--reminder\|--no-reminder] [--transaction-id] [--json]` | `event.create` | PERSO-255 |
| `mp event create` on an account without a server calendar, `[--cc]... [--uid [--sequence]] [--transaction-id] [-s\|--no-signature] [-y]` | `send.invite`, with the preview, the `UID` and the prompt in the client | P4-U12, PERSO-437 |
| `mp event update <event> [--account] [--summary] [--start] [--end\|--duration] [--all-day] [--zone] [--location\|--clear-location] [--body\|--body-file\|--clear-body] [--to]... [--optional]... [--room]... [--clear-attendees] [--teams] [--reminder\|--no-reminder] [--show-as] [--json]` | `event.update` | PERSO-255 |
| `mp event cancel <event> [--account] [--comment] [--json]` | `event.cancel` | PERSO-255 |
| `mp event delete <event> [--account] [--json]` | `event.delete` | PERSO-255 |
| `mp event respond <selector> accept\|tentative\|decline [--mailbox] [--comment] [--no-send-response]` | `message.invite`, then `event.get` and `event.respond` on its `event_id`, else on `imip:<row_id>` | P4-U14, PERSO-200 |
| `mp util gc [--dry-run] [--force] [--all-accounts]` | one `diagnostic.store_gc` per account | P4-U14 |
| `mp util cutover [--account] [--dry-run]` | one `config.cutover` per account | P4-U14 |
| `mp config show` | `config.get`, `account.credentials` | P4-U14, 2026-10-22 |
| `mp config init`, `mp config add-account` | `config.get` before the first prompt, `config.probe` for each connection test and mailbox list, `config.oauth2_login` with a `candidate`, then `config.init` or `config.add_account` and `config.set_password` | P4-U14, 2026-10-22 |
| `mp config set-password [smtp\|imap] [--account] [--stdin]` | `config.set_password`, with the `dialoguer` prompt in the client; without a kind one call with no `kind` stores the password as both (PERSO-297) | P4-U14 |
| `mp config oauth2-login [--account]` | `config.oauth2_login`, with the device-code block rendered in the client | P4-U14 |
| `mp config reset-secrets` | `config.get`, then `config.reset_secrets` and one `config.set_password` per re-entered credential | P4-U14 |
| `mp config open` | the first of `$VISUAL` and `$EDITOR` naming a terminal editor, else the first one set (`mp_core::editor`), in the client on `config.toml`, then `config.reload` when the file changed and nothing when it did not, the load warnings read in the client from the file it reloaded | PERSO-320 |
| `mp sync`'s post-sync retention sweep | `diagnostic.store_gc`, on the connection the sync already follows | P4-U15 |
| `mp hooks list [--json]` | one `hook.list` per account, in configuration order | #0135 |
| `mp hooks test <hook> <selector> [--mailbox] [--json]` | `hook.test` | #0135 |
| `mp hooks replay <hook> <selector> [--mailbox]` | `hook.replay` | #0135 |
| `mp account list` | `account.list`, behind `mp account list --daemon` | P2-U11 |
| `mp` (the TUI) | `state.bootstrap`, once at startup, on a session that stays open for the run | P5-U2 |
| `mp`'s mailbox list, sidebar counts and preview body | `message.list_stream` / `draft.list` per mailbox open, `mailbox.list` per recount, `message.get` per cursor move | P5-U4 |
| `mp`'s five message mutations (`a`, `d`, `u`, `*`, the quick move) | `message.archive`, `message.delete`, `message.set_read`, `message.set_flag`, `message.move`, all with `settle: false`; the daemon drains the queued ops 1.5 s after the account's last one (#0133) | P5-U6 |
| `mp`'s draft keys (`cA`, `cD`, `d` on a drafts row, `e`, `ce`) | `draft.approve`, `draft.demote`, `draft.discard`, `draft.path` | P5-U6 |
| `mp`'s two sync keys and the startup auto-fetch | `sync.quick` / `sync.full`, then `operation.status` polled to a terminal state | P5-U6 |
| `mp`'s `cX` and its RSVP key | `send.approved`, `calendar.rsvp`, the same wait | P5-U6 |
| `mp`'s search overlay, local pass | `message.search` with `body: true` | P5-U6 |
| `mp`'s reply, forward and compose-wizard forward | `draft.reply` / `draft.forward` by `row_id` | P5-U6 |
| `mp`'s attachment key and browser key | `message.attachments`, then `message.materialise_attachment` per part; `message.materialise_html` | P5-U6, PERSO-222 |

The TUI's row is a session rather than a call: `mp` with no arguments connects through the same `client_session` every command above goes through, before it takes over the terminal, and holds the connection until the user quits.
It paints its shell first and applies the snapshot when it lands, so a slow daemon costs a beat of zeroed counts rather than a blank terminal.
A daemon it cannot reach ends the run with the ordinary exit-4 diagnostic, on a terminal that is still in its normal mode.
Its handshake requires `message.list_stream` (`TUI_REQUIRED_CAPABILITIES` in `src/daemon/client.rs`), which no one-shot command does, so a daemon too old to stream a mailbox ends the run at once with that diagnostic, naming the daemon's version and this build's, and `mp daemon restart` as the way out, instead of starting the TUI over mailboxes that open empty.

Since P5-U4 the three reads a frame needs go the same way, through `crate::tui::queries` and the session the `App` holds.
The two that can wait keep the thread they always had and block on a call rather than on a store open: the mailbox load of `Action::LoadMailbox` and the per-account count of the two-phase startup, both through a `Session::handle()` a worker thread can own, so nothing about the load moved onto the draw thread.
The preview body is the one synchronous read, one `message.get` per cursor move behind the memo that already made a frame on an unchanged selection cost nothing, which is the number `.agents/plans/preview-latency.md` budgets.
The listing is transferred whole, once per mailbox open, as `docs/baselines/decisions/list-transfer.md` decided; the row deltas that keep it current decode here already and are applied by nothing until P5-U8 drains the event stream.
Since #0138 the transfer is `message.list_stream`: the daemon reads the mailbox on its blocking pool, answers with its `total`, and streams the rows in `message.rows` chunks of about 1 MiB, which the session thread collects into one list before the loader thread sees it.
A mailbox past the 16 MiB response cap therefore opens; only `message.list` with `limit: null` still answers `frame_too_large` there, about 34 000 rows, for a client that still sends it (`docs/baselines/message-list-unbounded.md`).
Every mailbox open is an operation, so its `operation.finished` reaches every subscribed client, and the TUI ignores it as it ignores any operation it did not start.
An `App` with no session at all reads nothing: an empty list, zeroed counts and an empty preview, each with a line in the log (P5-U10e).
The store-backed readers it used to fall back to are `src/tui_tests/oracle.rs`, in the crate that owns the store, where they are the oracle every daemon-backed answer is compared against.

Since P5-U6 the actions go the same way, through `mp_tui::commands` and the same session.
No call site is left on the direct path: `TUI_ACTION_ENGINE_RESIDUE` (`src/tui_tests/actions.rs`) is empty since P5-U10c-I2, and since P5-U10f the TUI is a crate that could not reach the engine if one came back.
The last three to go were `RD-06`'s Markdown rendition, `LST-09`'s `message.fetch` and `RD-07`'s selector, and `SND-04`'s undo-send hold went in P6-U2 when the hold became the daemon's.

**An operation is awaited on the event stream, not polled.**
`sync.quick`, `sync.full`, `send.approved` and `calendar.rsvp` answer `{operation_id}` at once and finish later.
Since P5-U8 the arm issues the call on the UI thread, records the id against what it is waiting for (`App::events`, `commands::start_operation`) and returns; the finish arrives as an `operation.finished` event on the subscription the connection has held since its first `state.bootstrap`, and `commands::settled` turns the payload into the same `BgResult` the arm has always posted.
A minute-long sync therefore costs one call and one event rather than six hundred `operation.status` reads, and the wait is a map entry rather than a thread.
The spinner is `bg_count`, raised when the operation starts and lowered by the event; operations still in that map when a bootstrap reports a new instance died with the previous daemon and are dropped there (`App::apply_bootstrap`), because nothing will ever finish them.
This is the mechanism `mp sync` already used from the CLI (`await_operation`, `src/main.rs`), and nothing in the tree waits on an operation without events.

The worker threads that remain are the ones that read rather than the ones that wait: the mailbox load of `Action::LoadMailbox` and the per-account count of the two-phase startup.
Their door onto the session is a **weak** sender, so quitting closes the channel under it: `Session::close` drops the strong sender and joins the session thread, and a worker holding a strong clone would make `q` wait for a call that is still in flight.
Weak, the worker's next session call fails with the closed-session error every other refusal uses, and the thread ends.

`mp config path` is the one domain command that never contacts a daemon: it computes a path and reads nothing, so it is on `needs_daemon`'s no-daemon list for good and is the `UNMIGRATED` control row of `tests/daemon_parity_harness.rs`.

What still answers in process, and why, is one group, three rows of `CLI_ENGINE_RESIDUE` in `tests/architecture_boundaries.rs`; Phase 4 left four, and the server leg of `mp mail search` (PERSO-175), `mp config show`'s secret column and token line (`account.credentials`) and the two setup wizards (`config.probe` and the `config.*` writers, both 2026-10-22) have moved onto the daemon since:

- **The startup preamble.** `init_secrets_backend` and the `SmtpConfig::load` under it print the `⚠ Could not load SMTP config: …` pair and the undecryptable-store exit that every `mp` invocation has printed since long before the daemon. They run before any socket and on the no-daemon list too, so routing them would move bytes on a command that must never need a daemon. `mp draft send-approved` prints the same line per account for the same reason.

A routed command produces the pre-daemon binary's bytes, refusals included: `tests/daemon_read_slice.rs` compares stdout, stderr and the exit code against `~/.cache/mp-oracle/pre-daemon/mp` over one seeded root, for every flag combination and every error case.
One sanctioned deviation since #0141: `mp mail show --mailbox <a folder the server never listed>` hands the miss to `message.fetch`, so its error line carries the daemon's refusal after the pre-daemon "no match"; `config show` gains its `[folders]` block, which the admin slice cuts before comparing.
That is why a refusal the daemon spelled out comes back typed rather than printed at the call site: `account_not_ready` becomes the sentence a store-less read has always produced, and the rest leaves through `main`'s ordinary error path, which is where the pre-daemon binary reported it.
The one `account_not_ready` that is not a failure is `state: "opening"`, an account whose store a daemon that has just started is still opening (PERSO-109): every routed call asks again every 200 ms for up to 120 s, saying `<account> is still opening its store, waiting` once on stderr when the wait has lasted a second.
`mp calendar list`, `view` and `reminders` without `-A` read every account at once, which the daemon answers without an account still opening rather than refusing, so they poll `account.list` the same way until no account is `opening` before they read.
`tests/daemon_draft_slice.rs` is the same gate for the draft slice, over a fixture whose drafts directories are stashed and restored between the two binaries, because half of those commands write.
`tests/daemon_admin_slice.rs` is the gate for the admin slice, and it masks nothing: the two values that would have forced a mask are removed at the fixture instead, the contact index's `built_at` by building the cache once before either binary runs, and an RSVP's `Message-ID` by keeping every row that actually sends one on the routed side.
`tests/daemon_mutation_slice.rs` is the gate for `mp mail archive`, `mp mail delete`, `mp draft delete`, `mp attachment open` and `mp attachment save`, with one row deliberately not byte-identical: `mp attachment open` prints the path it handed the opener, and a daemon-materialised file lives under `<data_dir>/runtime/handles/<handle>/` rather than in the client's own temp directory, so that row is compared with the two directories masked.
`mp attachment save` is the mirror image of it: the absolute destination is what crosses the socket, and the spelling the user typed is what the `✓` lines print.
The direct engine paths those commands used are gone (P4-U15).
`tests/daemon_send_slice.rs` is the gate for the send slice, over a fixture that adds a Graph account, an SMTP account with no credentials and a seeded outbox in every state the listing renders.
Its successful sends are routed-side assertions rather than parity rows, because they move an account onto the fake SMTP and IMAP servers of `tests/support/` (PERSO-331), which the pre-daemon oracle has no account on.

`tests/daemon_sync_slice.rs` is the gate for the sync/watch slice, with one sanctioned deviation: `mp watch --mailbox` naming anything but INBOX prints one extra line on stderr saying so, and that line is masked in that row alone.

`mp sync` is the one routed command that follows an operation rather than a call. It bootstraps first, because `operation.progress` and `operation.finished` reach bootstrapped connections only, and it renders every line it prints from those payloads through `mp_client::format`: the drain reports from the progress events, the summary from the `sync.completed` payload the result carries. There is no client-side budget on the wait, exactly as there was no budget on the in-process pass.

The daemon opens the secrets backend at startup once a configuration loaded, and on first use when it started with none; the methods that read a credential are, from P4-U8, `message.archive` and `message.delete` and from P4-U10 the whole sync slice: they load the account's IMAP or Graph credentials, and an account with none refuses with the `mp config set-password` sentence *before* the store is touched, so the row stays where it was.
A daemon with no configuration, an invalid one or one without accounts opens no backend for `account.credentials` (`mp config show`): it answers an empty list, so the backend the first configuration names is still the one that opens (PERSO-365).

## Exit codes

`0` is success, and for `status` it means a daemon answered.

`1` is a generic failure, and for `status` it means no daemon is running.
A routed command also exits 1 when the daemon refuses the call for a reason it spelled out, an unknown account or a mailbox the account does not have, since that is an ordinary command failure that happens to have travelled over a socket.

`3` is reserved for an incompatible daemon and prints the `mp daemon restart` command.
No Phase 2 path emits it: the lifecycle commands negotiate no protocol version, and a routed command that fails the handshake reports the reason and exits 4.
The code is pinned here and in the protocol document so the unit that adds the client-side version check does not have to invent one.

`4` is a daemon that is unavailable or failed to start.
`mp daemon start` exits 4 when the child dies or never becomes ready, printing the daemon log path, the newest structured log and the `mp daemon run` command to reproduce the failure in the foreground.
A client command exits 4 when it cannot connect, cannot handshake, cannot start a daemon within the bound, or loses the daemon mid-call, and it never falls back to answering in process.
Its message carries the socket path, the daemon log path and the `mp daemon run` command, so the user has something to type rather than only a number; a command that lost the daemon mid-call says the daemon went away while it ran instead, with the daemon log path and the next step for that command, since a daemon may already be serving again.
`mp sync` is the one exception to losing the daemon mid-call: when the daemon announced its stop (`daemon.shutting_down`) before the pass ended, the pass was cut short by a stop someone asked for, so `mp sync` prints "Sync of <account> cut short by the daemon stopping: …" on stderr and exits 1, as for a failed account, whether the pass then ends cancelled, failed or with the connection (see `mp daemon stop` above).

`2` is not available to the daemon; `mp watch --timeout` already owns it.

## Runtime files

Everything the daemon needs on disk lives in one directory below the data root, so pointing `MAILYPOPPINS_DATA_DIR` at a tempdir moves a whole daemon instance with it.
A profile (`mp --profile demo`, PERSO-176) moves the data root to `<data_dir>/profiles/demo`, so its daemon has its own socket and start lock and runs beside the default profile's.
A profile's daemon is not the long-lived one: once a client has come and gone, it stops through the orderly shutdown after a minute with no client connected, so a chain of commands or a TUI restart still finds it and a demo leaves nothing running; the default profile's daemon never stops on its own.

```
<data_dir>/runtime/                    dir mode 0700
<data_dir>/runtime/daemon.sock         socket mode 0600
<data_dir>/runtime/daemon.start.lock   flock target, never unlinked
<data_dir>/runtime/daemon.restart.lock flock target, never unlinked
<data_dir>/runtime/daemon.pid          diagnostic only, never the lock
<data_dir>/runtime/daemon.json         instance metadata
<data_dir>/runtime/handles/<h>/<name>  one materialised handle's file, dir mode 0700
```

The directory mode is enforced rather than assumed.
Every start calls `ensure_runtime_dir`, which creates the directory when it is missing and tightens it to 0700 when an older build, a lax umask or a hand-rolled `mkdir` left it group-readable.
The socket is bound under `umask(0177)` and then `chmod`ed to 0600, so there is no window at a looser mode.
`daemon.pid` and `daemon.json` are written 0600 too.

`daemon.json` carries the application version, the protocol range, the instance id, the pid, the RFC 3339 start time, and the canonicalised data and config directories.
It is what a client reads when nothing answers the socket, which is how `mp daemon stop` finds a pid to signal.

### The start lock

`daemon.start.lock` is an advisory `flock` taken non-blocking, and it is the primitive that makes concurrent starts safe.
Its lifetime is the file descriptor's, so the kernel releases it on exit however the process died, which is the guarantee a pid file cannot give: a pid file reader finds a number that may name a dead process or a recycled one.

The lock file is never unlinked.
Two starters that each created a different inode under the same name would both take a lock and both win, which is the one failure mode this design exists to prevent.

`mp daemon run` takes the lock itself and drops it once the socket is bound and the runtime files are written; from there the bound socket is what excludes a second daemon.
A child spawned by `mp daemon start` does not take it, because its parent holds it.

### The socket probe

`probe_socket` classifies a path and changes nothing.
It stats with `symlink_metadata` rather than `metadata`, because following a symlink would point the unlink and the connect at two different questions.

- `Absent`: nothing is there. Bind and serve.
- `Live`: a connection was accepted. Never unlinked.
- `Stale`: our own 0600 socket, owned by this uid, refusing connections. The only classification that may be removed.
- `Unsafe`: anything else, with a reason. Never unlinked and never used.

A path is `Unsafe` when it is not a socket (a regular file, a directory, a symlink), when its owner is not the effective uid, when its mode is anything but 0600 including a stray execute bit, when it cannot be stat'ed, or when the connection attempt fails with something other than a refusal.
The metadata checks run before the connection attempt, so an unsafe path is reported unsafe whether or not something answers on it.
`Unsafe` outranks `Stale`, because a daemon that deletes a file it does not understand is a daemon that deletes user data.

`remove_stale_socket` unlinks only for `Stale`.
Every other classification is an error, `Absent` included: deleting nothing is cheap, but a caller that reached that call has lost track of its own state and should hear about it rather than proceed on a wrong belief.

### Shutdown

A stop runs eight steps, in `src/daemon/shutdown.rs`, and the order is the contract:

1. **mark shutting down** - from here every method but `daemon.status` and a repeated `daemon.stop` is `-32009`, `initialize` included;
2. **cancel every armed undo-send hold**, publishing `send.hold_cancelled`, leaving the drafts `approved`;
3. **announce**: one `daemon.shutting_down` event to every bootstrapped connection, carrying `{grace_secs, pending}`;
4. **answer** the `daemon.stop` with the effective grace and what is still live;
5. **the grace**: wait up to it for those operations to settle, then cancel whatever is left;
6. **stop the watchers and the account runtimes**, which is what releases the engine locks;
7. **report**: `daemon.stopped` on the connection that asked, as its last frame, and close every connection;
8. **unlink** its own socket, `daemon.pid` and `daemon.json`, and exit 0.

A hold is cancelled at step 2 and therefore never appears in `pending` or in `unsettled`: waiting out a window whose whole point is that the user may still close it would send mail nobody could stop any more, the client that would have pressed `U` losing its socket in the same second.

The grace is a ceiling and never a sleep.
With nothing live at step 4 the daemon does not enter it at all, which is what keeps stopping an idle daemon as cheap as it has always been: every fixture in the test tree stops one.

Two guards cover the three files. The socket and `daemon.json` are unlinked only while `daemon.json` still names this instance; `daemon.pid` only while it still holds this process's pid. Either way a daemon that started after us keeps its metadata, its pid file and its socket through our exit.
`SIGTERM` and `SIGINT` run the same eight steps with the default grace, so a unit stopped by systemd or launchd and a foreground daemon killed with Ctrl-C are as graceful as a typed `mp daemon stop`; the only step a signal skips is the report, which has no connection to travel on.

## Configuration ownership

The daemon reads `config.toml` once, at startup, and owns it from then on.
What it holds is a `ConfigStore` (`src/daemon/config.rs`): the loaded `GlobalConfig`, the state it is in (`ok`, `absent`, `invalid`), the file it came from, and a revision that starts at 0 and moves by one per successful swap.
Every read method resolves its account against that store rather than against a list captured at startup, so a reload is visible to the next `account.list` without a restart, and `mp daemon status` lists the accounts the live configuration names.

Nothing watches the file yet: a swap happens when a client asks for one, through `config.reload`, `config.init` or `config.add_account`.
`mp config open` and the TUI's `sc` ask for one when the editor they ran changed the file (PERSO-320).
The file watcher is a later unit; the mechanism it will drive is this one.

A swap is atomic in the sense that matters: the candidate is parsed and validated in full before anything is stopped, written or installed.
A candidate that does not load leaves the previous snapshot live, its runtimes running and their engine locks held, and the revision where it was; the caller gets `-32007` with `{path, line?, message}` and every bootstrapped client gets the same three fields as a `config.invalid` event.
A candidate that loads is installed, and then the runtimes are reconciled in one order: stop the accounts that went, restart the accounts whose effective configuration changed (what `config.get` reports for the account, plus the role folders, folder overrides and draft mirror switch it leaves out), start the accounts that appeared, and announce the whole thing with one `config.changed`.

`config.reload` returns only once every runtime it touched has settled, so a removed account's engine lock is free by the time the call answers and an account can be renamed in one edit without the new runtime racing the old one.
A runtime the swap stops or replaces is retired first: it refuses every tick from then on, and the swap waits up to 60 seconds for the tick already running to finish before it releases the engine lock and starts the replacement, which therefore comes up `ready`; a tick that outlives the 60 seconds keeps the lock until it ends, and the replacement comes up `blocked`.
A started runtime creates its account directory if it is missing, exactly as `mp config init` does, so an account added by a hand edit comes up the same way as one added through `config.add_account`.
An account the swap added has no local store yet, so it settles `blocked` rather than `ready` until something syncs it; see [Account runtimes](#account-runtimes).

Secrets go in through `config.set_password` and nowhere else, under the keys the pre-daemon binary already reads (`smtp-password-<account>`, `imap-password-<account>`).
The backend is opened on first use, not at startup: a first run has no configuration to select one from.
It is a process-wide singleton, so a `secrets_backend` change in `config.toml` takes a daemon restart even though the rest of the swap is live.

The wire shapes, the error payloads and the two event kinds are in [daemon-protocol.md](daemon-protocol.md).

## The draft and signature watcher

The daemon polls every `<account_dir>/drafts/*.md` and every `<config_dir>/signatures/*.md` once a second and publishes what settled (`src/daemon/watch.rs`).
It is the TUI's one-second fingerprint poll moved into the daemon, with no `notify` dependency, one `stat` per file per poll and no file contents read while looking.

It runs independently of the account runtimes: it opens no store and takes no engine lock, so an account whose runtime is blocked still has its drafts watched.
The roots are one per configured account plus the global signatures directory, re-derived by every successful `config.reload`, so an added account is watched from the next poll and a removed one is forgotten with its rows.
A root that does not exist is an empty root and is picked up on the poll after it appears: an account that has never had a draft is not a startup failure.

A change settles only after it has held still for 300 ms, and that debounce is what makes an editor's save one event.
A file whose `(mtime, size)` moved becomes pending; a pending file that moves again restarts its window; a pending file that has held still for the debounce is reparsed once, in the state it is in at that moment.
Absence is debounced the same way, so `:w` with `backupcopy=no` - rename the original away, create a new file at the same path - is one `draft.changed` rather than a removal followed by an addition that flickers the row out of every client's list.
A file that appeared and vanished inside one window is never announced, and therefore never withdrawn.

A draft that parses travels as `draft.changed`, one that does not as `draft.invalid` with a diagnostic, and a draft that was announced and is now gone as `state.remove` of `draft:<account>/<id>`.
A signature travels as the lifecycle event `signature.changed`.

The watcher never opens a draft for writing: not to mint an `id:`, not to normalise, not to restore a file it saw disappear.

On an account that mirrors its drafts to the server (PERSO-139), the watcher also gives each draft its `server` member, from the mirror state the account's runtime hands it after every drain and at start (`MirrorState`: the `draft_sync` rows and the drafts whose push was parked `failed`), so it still opens no store.
A settled draft whose bytes are not the ones its server copy was written from owes a push, and the watcher asks the account's runtime for a drain (`AccountRuntime::request_drain`); the drain queues the push (`ServerOp::PushDraft`) and runs it like a queued archive, `DRAIN_DEBOUNCE` after the save.
A new mirror state describes again only the drafts whose row or failure moved, and every draft of the account the first time or when the switch flips; a conflict copy appearing or going describes the draft beside it again.
The account runtime reconciles the drafts with the server Drafts folder after every sync body, whether the mail folders synced or not: a copy edited elsewhere is pulled into its file, a draft edited on both sides gets a `<name>.conflict.md` beside it, a draft whose copy was sent or deleted elsewhere moves to `drafts/.retired/`, and a draft mp pushed on another machine is written here under its own id.
A conflict copy whose draft went (no file in `drafts/` carries the draft's id and `drafts/.retired/` holds it: deleted, discarded or sent here, or retired because its server copy went) stops being a conflict (PERSO-395): its `conflict_of` is cleared and it takes the draft's file name, or the first free `<name>-<n>.md`; the reconcile does it at its end and every drain's owed-push scan (`enqueue_owed`) at its start, so the copy is pushed like any draft at the next drain.
The user settles a conflict by hand (PERSO-395), before the scans do or instead of them: `mp draft resolve <selector> --keep local|server`, or `cL` or `cS` on the row in the TUI's or the desktop app's Drafts, or the desktop row's two buttons, after a confirm naming the text that goes, which call the daemon's `draft.resolve`.
The selector names the conflict copy or a draft with exactly one; a draft with no copy is refused as not in conflict, and one with several names them, to be resolved one by one.
Keeping the server's text retires the copy to `drafts/.retired/` and touches nothing else, since a copy is never pushed.
Keeping the local text retires the draft as a discard does (refused while a send holds it, the delete of its server copy queued) and promotes the copy as above, under its own id and the draft's name, then asks for a drain, which deletes the server copy and pushes the local text; no two files ever hold one id.
When the draft is gone, keeping the server's text is refused, there being none, and keeping the local text only promotes the copy, retiring nothing.
Either keep is refused while a send holds the copy, and while the draft's file does not parse (a draft half-typed in an editor), since the resolve could not tell whether the draft is gone.
An editor that still had the copy open and saves it again writes back a file with the promoted draft's id; the same scans make it a conflict copy of that draft, under a fresh id.
The promoted draft carries `replaces:` naming the draft it took the place of; when that draft was retired because its copy went and the copy comes back (the other machine pushed it again), the reconcile brings it back as a conflict copy of the promoted draft, with the copy's text, and deletes the copy, instead of reviving it as a second draft.
A failed reconcile is a warning in the log, never the tick's error, and the next tick tries again.
Between ticks a drafts poll (`src/daemon/runtime/drafts_poll.rs`) runs the reconcile on its own, without a sync, once the account has gone `DRAFTS_POLL` (60 s, a constant) since its last tick or poll; it runs under the runtime's turn, and an account that does not mirror, has no IMAP server, has `sync_interval_secs = 0` or syncs at least once a minute gets none.
A reconcile that changed something logs `[drafts] reconciled <account> against <folder>: ...` at info, and one that found everything in step logs only at debug.
A send asks its account's runtime for a drain when it ends, so the delete of the sent draft's server copy and the `\Answered` flag it queued go out `DRAIN_DEBOUNCE` later rather than at the next tick.
That is why a draft with no `id:` is announced under its file stem, where the explicit index refresh would mint one: minting inside a watcher means writing to a file an editor is holding open, which is the exact burst the debounce exists to survive.
A file that will not parse is left byte-identical, mtime included, which is also what keeps it from republishing the same diagnostic on every poll.

## Materialised handles

`message.materialise_attachment` and `message.materialise_html` write the bytes a client asked for into `<data_dir>/runtime/handles/<handle>/<name>`, one directory per handle at mode 0700, and answer with the path (`src/daemon/handles.rs`).
The wire shapes are in [daemon-protocol.md](daemon-protocol.md#materialised-handles); what follows is what the files and the lifetime do to a running daemon.

A handle lives ten minutes by default and is released by `message.release_handle` or by expiry, never by a disconnect: a viewer holding an open file must not lose it because the socket that asked for it went away.
While it lives it pins the blobs it read, and the retention sweep skips them, so a sweep running beside a viewer evicts something else or nothing.

**Reaping is lazy.**
Every handle call first drops the entries that expired since the last one and unlinks their directories; there is no periodic tick.
The pin is already false the instant a handle expires - the table answers "is this blob spoken for *now*", not "was the last tick recent enough" - so a reaper would buy nothing a sweep needs, and its interval would be one more thing to get wrong.
What that costs is a daemon nobody calls keeping expired scratch on disk until the next call; it sits inside the 0700 runtime directory, and the next materialisation clears it.
A daemon that exits, cleanly with handles live or by a crash, leaves `handles/` behind, and the next daemon removes the whole directory as it starts, once the start lock is held and the socket probe has found no live daemon; it is scratch under `runtime/`, and removing the whole tree is safe with no daemon running.

Since P5-U6 the TUI's attachment key and browser key mint handles too, and neither releases: what the key just launched is a file opener or a browser, and releasing under it would unlink the file it is reading (the rule `ATT-01` already stated for `mp attachment open`).
That changes one thing the TUI never had: a lifetime. A materialised attachment used to sit in `parse::materialisation_dir(<row id>)` until the temp directory was swept; it now vanishes ten minutes after the key was pressed.
Ten minutes is longer than the gap between opening a picker and saving from it, and `MAILYPOPPINS_DAEMON_HANDLE_TTL_MS` moves it, but a client that wants a permanent artifact copies the file, which is what `ATT-02`'s save already does.

## Account runtimes

The daemon starts one `AccountRuntime` per configured account (`src/daemon/runtime/account.rs`), and has done since P5-U8; the environment opt-in that used to gate them is gone.
The starts run off the startup path, on `spawn_blocking`, because each one takes an advisory lock and opens SQLite; the socket is already accepting connections while they happen.

An account is `opening` from the moment the daemon lists it until its start comes back, then `ready` or `blocked`.
That is what `mp daemon status --json` prints and what a bootstrapped client receives as an `account.state_changed` event, and the two cannot disagree: the runtime table is filled before the change is committed.
A start that fails outright, an unusable account directory or an unopenable store, reads as `blocked` with the failure as its reason.

**An account with no local store gets no runtime**, and is reported `blocked` with `<account> has no local store yet; run `mp sync` to create one`.
The reason is not tidiness: opening a store creates it, and an empty database under an account nobody has synced would turn every read method's `-32006` refusal into an empty answer, so a user who configured an account and has not synced it would be told it has no mail rather than that it has no store.
The first `mp sync` creates the store through the guarded path, and the runtime comes up with the next daemon start.

### The watcher

A ready runtime watches its account's server, which is what the TUI used to do per client (`src/daemon/runtime/watcher.rs`, P5-U8).
An IMAP account holds a 300-second IDLE round on INBOX and renews it; a Graph account walks the inbox's `/messages/delta` every 60 seconds from the resume point the previous round left, one empty page when nothing changed, and only a tenant that gives no delta token has its inbox listed and compared as a *set* of ids, because one arrival plus one archive inside a minute leaves the count unchanged (PERSO-223).
A round that sees the mailbox move runs one quick tick, which publishes `sync.completed` with the arrivals it ingested and one count change per mailbox whose totals moved; a round that fails backs off from 30 seconds to 5 minutes and says so in the log.
A blocked runtime does not watch: the engine holding the lock is watching the same mailbox.
A watcher belongs to the runtime it was spawned for, never to the account's name, and stops the moment that runtime is retired or dropped, mid-round included, so after a swap that changes an account only the replacement's watcher triggers ticks.
The old watcher's IDLE round in flight runs on its own OS thread (`off_thread` in `src/daemon/runtime/account.rs`) and cannot be cancelled there, so its connection stays open until that round ends, up to the 300-second `IDLE_ROUND_SECS`; its outcome goes nowhere.

An IMAP server that stops answering mid-turn does not hold the account (PERSO-394).
After the login, every command on a connection, pooled or the watcher's, fails once the connection has sent nothing for two minutes while the command waits (`src/imap_client/silence.rs`; a byte counts as soon as it reaches the socket, before TLS has a whole record), with an error naming the server and the command (`IMAP server host:993 went silent: no answer to UID FETCH in 120s`).
The connection is then dead to mp: the pool drops it rather than lending it again, and a sync pass ends on the error as it does on a refused login, so the turn ends and the next tick dials afresh.
The IDLE wait itself is exempt, since a server in IDLE is silent by design; the SELECT before it and the DONE after it are not.
The wait ends at its round's bound however often the server says `* OK Still here` meanwhile, and the round then expires as a quiet one does.
The socket also carries TCP keepalive (first probe after 60 s idle, then every 15 s), which ends a connection whose peer vanished during the IDLE wait.
This is a watch and not a scheduler - it reacts to a server saying something changed, and it hears only INBOX - so the periodic tick below covers the rest.

### The scheduler

A ready runtime with an IMAP or Graph server also runs a scheduler (`src/daemon/runtime/scheduler.rs`, #0134), spawned beside the watcher and the drainer and bound to the runtime the same way.
It runs one quick tick once the account has gone `[accounts.imap] sync_interval_secs` without one: 900 seconds by default, `0` turns it off, and a value under 60 is raised to 60.
The interval is measured from the end of the last tick of any origin (a manual `mp sync`, a TUI sync key, a client's startup fetch, a watcher round, the scheduler itself), which the runtime records as each tick that ran a body finishes, so another tick pushes the scheduled one back; a drain is not a tick and moves nothing.
The first scheduled tick runs ten seconds after the runtime comes up (`STARTUP_TICK`, PERSO-178), so a daemon start or restart syncs every account once even with no client asking; a tick of any origin that finishes before then (a client's startup fetch) cancels it, and a client's fetch still running then is joined.
It is what catches everything the watcher cannot hear: a change in any mailbox other than INBOX, a queued op or an outbox Sent copy waiting out its backoff, a body fetch the deadline cut short, an IDLE connection the server dropped silently, and an account with no client open at all.
The scheduled tick goes through the same `tick_and_publish` as the watcher's, so it publishes `sync.completed` and the counts that moved exactly as a watcher tick does; it joins a tick already running, and it waits for a drain in flight through the runtime's turn.
A blocked runtime, a local-only account and an interval of `0` get no scheduler.
An account whose one server is its calendar's (a `calendar_backend` and no IMAP, SMTP or Graph mail, such as a calendar-only EWS account, PERSO-318) is scheduled like the others: the daemon creates its store on its own, with no mail pass, its runtime comes up ready, and its tick runs no drain and no mail pass, only the calendar sync that follows every tick; a failure of that sync is the tick's own error, and `mp sync` of the account runs the same tick and says the calendar synced or why it did not.
A Graph account is scheduled like an IMAP one and reads the same `[accounts.imap] sync_interval_secs` (the default when it has no `[accounts.imap]` table); its tick runs the Graph orchestrator over every folder the account's catalogue syncs (#0141), so `mp sync -A <graph account>` without `--mailbox` goes through the runtime too.
Changing `sync_interval_secs` changes the effective account, so `config.reload` restarts that account's runtime and the scheduler comes back with the new interval.
Accounts are not staggered: each runtime's clock starts when it comes up and ticks run on independent runtimes, so two accounts ticking in the same second contend for nothing.

### The drainer

A ready runtime with a server also runs a drainer (`src/daemon/runtime/drainer.rs`, #0133), spawned beside the watcher and bound to the runtime the same way.
A `settle: false` mutation, which is every mutation the TUI makes, commits its row change and the op it owes and then calls `AccountRuntime::request_drain`, which only records the request; the RPC answer does not wait for anything.
Once an account's requests have been quiet for `DRAIN_DEBOUNCE` (1.5 s, a constant and not a config key) the drainer runs `AccountRuntime::drain`: the outbox, then the mutation queue, through the same hooks a tick's drains use, and no sync.
The debounce trails, so a thousand-row selection, one call per row, is one drain after the last row.
A drainer that starts counts as one request, so it drains once a quiet period after the runtime comes up: rows queued with nobody left to ask (a restart inside the debounce, a mutation that found no runtime while a swap was replacing it) do not wait for the next mutation, and a clean account pays one `COUNT`.

A drain and a tick's run hold the same runtime turn, so they never run side by side: a drain requested during a tick waits for it and then drains, which is what catches an op queued after the tick's tail drain read the queue.
The turn does not cover every guarded pass in the process: the post-send outbox drain and a guarded `mp sync --mailbox` or `--dry-run` take the engine gate without it.
A mutation drain that finds ops owed and loses the gate to one of them drains nothing and loses nothing, and the drainer retries it after a backoff that starts at 1.5 s and doubles, six times at most (about a minute and a half in all); what is still queued after that waits for the next request or tick.
A retired runtime refuses the drain, and a blocked one gets no drainer at all.

A drain that rolled ops back publishes `mutations.rolled_back` `{account, failed}`, which the TUI shows as the tick's rollback warning and answers with a reload of the account's rows; it is never a `sync.completed`, because that would move the `last_sync` ledger for a drain that ran no sync.
Every drain that ran then publishes one count change per mailbox whose counts differ from the canonical state's, so the sidebar converges on what the mutations left.
An op that fails and still has retries left stays queued with its backoff, and the next tick (at the latest the scheduled one), or the next drain a later mutation asks for, retries it.

### The turn's watchdog

The turn records what holds it and since when (`src/daemon/runtime/turn.rs`, PERSO-394): a step of a tick (`the sync body of a Full tick`, `the head outbox drain of a Quick tick`), `the outbox drain` or `the mutation-queue drain` of a drain, `the drafts reconcile`, `a send` or `the retirement`.
An operation that never returns, such as a request on a dead connection, holds the turn and stalls everything else on the account, with no error to show for it.
So once a holder has kept the turn past the threshold, the daemon logs one WARN naming the account, the operation and how long, then one more per further threshold period, never one per tick; when it lets go, one INFO line says after how long it released the turn.
`mp daemon status` and `mp daemon health` add `turn held by the drafts reconcile for 3h12m` to the account's line, from the `stuck_turn` of the account in `daemon.status` and `diagnostic.health`.
The threshold is 15 minutes, or a quick Graph pass's ceiling (twenty body-fetch deadlines) plus 5 minutes when that is longer, never more than a day (`stuck_after`; the ceiling saturates, so no configured deadline overflows it).
Nothing an account legitimately does holds the turn that long in one stretch: a quick pass is bounded by its body budget, and a full IMAP tick lets go of the turn between two slices of it.
A new account's first sync is not watched: it runs before the account has a runtime, and the runtime starts once it ends.
A full tick on a running account without a bound, a Graph one or an IMAP one with `body_fetch_deadline_secs = 0`, can hold the turn past the threshold while it is still making progress on a large mailbox; the warning is then true, since sends and drains do wait, and names the full tick's sync body.

### Sends the outbox retries on its own

A send that reached no server for any recipient it still owes (the lookup, the connect or the TLS handshake failed: `RecipientVerdict::Unreached`, PERSO-330) is not parked.
Its row stays `pending_send` one attempt older, the recipients it never reached recorded as `unsent:` lines of its envelope and its `last_error` saying `not sent to <rcpt>: could not connect ...; nothing was sent`, and the first drain that finds its backoff over sends it again.
The backoff is the outbox's own (`outbox::backoff_secs`, 30 s doubling to 900 s), and no timer of its own drives the retries: the drains of every tick (the scheduler's, the watcher's, a client's sync) and the drainer's after any mutation each try the row once its backoff is over.
Once the server answers again, the row goes out with the next such drain: with the default `sync_interval_secs` and no client doing anything, at most the 900 s backoff cap plus one 900 s interval later, about 30 minutes (a drain that ran just before the backoff ended leaves it to the next scheduled tick); `mp outbox list` names the minute of its next try, `mp sync` or any mutation drains sooner, and an account with `sync_interval_secs = 0` has no scheduled tick, so only those and the watcher's ticks send it.
A pass the server took for some recipients is retried for the rest alone, since the envelope's `delivered:` and `rejected:` lines take them out of what it still owes; a pass with any recipient the server gave no verdict for (`Unknown`: a deadline, a connection lost mid-conversation) parks the row in `failed` at once, as before, since the server may hold the message and a re-send could deliver it twice.
The retries stop `outbox::UNREACHED_RETRY_SECS` (24 hours) after the row's `created`, the moment the send was queued, so nothing leaves more than a day after it was written: a pass that reaches no server after that, or the sweep of the next drain, which then dials nothing, parks the row in `failed` with a `retry-stopped:` envelope line.
`send.outbox_list` reports such a row as `retry_stopped`, `mp outbox list` indents `stopped retrying 24 hours after it was queued without reaching the server, so nothing was sent: mp outbox retry <id> sends it` under it, the TUI's status line and the desktop's notice say it once (on the invalidation below, or on the next bootstrap for a row parked while no client ran), and `mp outbox retry` sends it with no second-delivery warning.
A pass that reaches the server for every recipient still owed and has it defer some of them (a 4xx) clears the `unsent:` lines, so the row returns to the outbox's older retry of a deferred send, under the same backoff and with no end: that is the one way a row that once reached no server can leave more than a day after it was queued.
A draft edited while its row waits stops the retries: the row is withdrawn unsent and the draft loses its approval ([architecture.md](architecture.md), "A draft edited while its message waits is not sent").
A row whose draft was sent or deleted on another machine is parked as failed instead, since that machine may have sent it: check the Sent folder, then `mp outbox retry <id>` or `mp outbox discard <id>`.
Everything the retries need is in the row (`created`, `attempts`, `updated` and the envelope), so a daemon restart keeps when the send was queued and how far its backoff has grown; the store's schema did not change.

The iMIP mail a write to a CalDAV server that does not schedule owes (PERSO-348) enters the outbox only after the server holds the write: the daemon mails it before it passes on any failure of the backend after the write, and from then on the outbox's guarantees above hold.
A daemon that dies between the server's write and the outbox's submission loses the mail of an update, a cancel or an answer, which carry no key: the server holds the change and nobody is told, and nothing on a restart sends it, since no intent is persisted before the write.
A create's invitation is kept under its transaction id instead: a retry with that id finds no outbox row, creates the event again, which adopts the server's, and mails the invitation then.
The account's outbox counts are published when they moved, as an `outbox:<account>` invalidation, by every committed tick (the scheduler's, the watcher's, and a sync a client asked for, through `server::commit_outcome`), by every drain the drainer runs (after a mutation, a send or an outbox retry, through `publish_changed_counts`), and by a cancelled sync; that is how an open client hears that the drains sent or parked a row; before PERSO-330 no path published one (the `outbox:<account>` a `send.outbox_discard` names among its affected resources is dropped by the server, as every command's are), so nothing told an open client that the drains had sent or parked a row.

### The hook runner

A ready runtime of an IMAP account with at least one `[[accounts.hooks]]` entry also runs a hook runner (`src/daemon/runtime/hook_runner.rs`, #0135), bound to the runtime the same way.
It scans once when it starts and again after every tick that ran a body, whatever asked for the tick, and runs what the scan claimed one command at a time, in UID order.
A blocked runtime, a local-only account and a Graph account (whose rows carry no raw message to authenticate) get no runner, and the log says why for an account that has hooks.
Editing a hook changes the effective account, so `config.reload` restarts the runtime and the runner comes back with the new hooks.
What it runs, and why only once, is [Mail hooks](#mail-hooks) below.

### The blocked-senders runner

Every ready runtime of an account with a server, IMAP or Graph, also runs a blocked-senders runner (`src/daemon/runtime/sender_runner.rs`, PERSO-261), bound to the runtime the same way and woken by the same ticks as the hook runner.
Each scan judges the Inbox rows that arrived since the last one against the block list in `<data_dir>/blocked-senders.json` (`mp block add`, `mp block remove`, `mp block list`) and moves a match to the account's Junk folder through the mutation queue, then asks for a drain and publishes the counts that moved.
The first scan after the Inbox has synced arms on the store and judges nothing, so mail already there never moves on its own; `mp block add` moves that mail itself unless given `--keep-existing`.
For an account whose store the daemon is still opening, that move is owed in `<data_dir>/blocked-senders-owed.json` and runs at the account's start, the next daemon's when this one stops first; a failed move stays in the file for the start after, and `mp block remove` drops the sender's (PERSO-109).
An account whose catalogue resolves no Junk folder (the server marks none `\Junk`, none carries a junk name, and `[accounts.mailboxes] junk` names none) keeps the mail, with a warning in the log, and `mp block add` names it.

### The engine lock

A ready runtime holds `<account_dir>/store.lock` for its whole lifetime, not for the length of one operation, which is what makes the daemon *the* engine for that account.
While it lives, `mp sync` in a terminal and an open TUI both refuse the ingest and the queue drains and leave them to the daemon (`Sync skipped: another engine is syncing '<account>'`), exactly as a second `mp sync` already did.
The lock is released when the daemon exits, by `close(2)`, so a crash leaves nothing to reap.

A runtime that cannot take the lock, because a `mp sync` or a TUI is holding it, still starts and reports `blocked`.
It opens the store and serves reads from it and runs no engine at all: no tick, no drain, no IMAP session.
This is the read-only degrade `src/engine_lock.rs` describes, and it is why starting a daemon while another client is mid-sync is safe rather than fatal.

### The read pool

Each runtime opens four read connections over the account's store (`docs/baselines/decisions/read-pool.md`), plus the writer connection a sync uses, which is not one of the four.
Every daemon read, from any client, checks a connection out and returns it on drop; when all four are out, the next read waits up to 30 seconds, then fails with an error naming the store.
Every pooled connection is opened through `Store::open`, so it carries the store's pragmas, `busy_timeout` included, and the first one created the store file if the account had never synced.

A runtime's store therefore exists from the moment it comes up ready, which is a change from Phase 3a: an account nobody has synced now has a `store.sqlite3` as soon as a daemon with the opt-in has started.

### Ticks

A tick is `run_tick_with_drains` (#0114) and nothing else: drain, sync, drain, with the tail drain running after a body that failed, and the outbox before the mutation queue in each drain.
The body's error is carried on the outcome rather than propagated, because the tail has already run by the time anyone hears about it.
A second tick arriving while one runs joins it and reports the running tick's outcome rather than starting a second engine pass: a `sync.quick` or `sync.full` that joined one settles with that tick's `sync.completed` payload as its result, which the tick's runner alone publishes.
The exception is a full request that finds a quick tick running (the watcher's, the scheduler's, a `mp sync -n`): it waits for that tick to end and then runs a full tick of its own, since the quick tick's outcome would report a full sync that never ran; a quick request joins whatever runs, and a full one joins a full one.
A full request cancelled while it waits ends cancelled having run nothing, and the quick tick it waited behind runs to its end, since that tick is not the sync the cancel was about.
Each quick tick with the usual bound carries the account's `imap.body_fetch_deadline_secs` as its body budget, spent by all its mailboxes together (PERSO-300), with `0` meaning unbounded.
The budget charges the network time of the body downloads, never their ingest, so a mailbox that ingests slowly runs on past it in wall-clock time.
A `mp sync`, `mp sync -n N` or `mp sync --full` of the whole account runs as a tick while the daemon is the account's engine, `-n` bounding the tick it runs, and a summary line says when it stopped at the deadline; what a quick tick's budget left behind is in the next quick tick's window of newest UIDs.
A `-n` above the usual 100, which asks for that many messages, and a full tick, which asks for every body, have no Graph ceiling and run their IMAP body in slices of the budget until no mailbox stopped at it (`tick_time` and `AccountRuntime::body_in_slices` in `src/daemon/runtime/account.rs`): an IMAP quick window never reaches the older bodies a cut full pass would leave, so the tick has to end complete, and between two slices it lets go of the account's turn, so a send of a draft with a server copy, a drain or a drafts reconcile waiting for the turn runs in between rather than behind the whole download.
Such a tick still reports one outcome and is stopped by its cancel (PERSO-321); slicing ends once a slice saved nothing, since another would only meet the same wall, and a Graph account, which spends no body budget, runs its full tick as one body.
The guarded pass (`mp sync --mailbox`, `mp sync --dry-run`, an account's first sync) stays unbounded whatever the config says.

A runtime ticks when its watcher sees the mailbox move, when a client asks, and when its scheduler finds it has gone `sync_interval_secs` without a tick (see the scheduler above).
The queues do not wait for a tick any more: the drainer above empties them after an interactive mutation without one.

### The calendar sync

After the tail drain, whatever the mail pass did, and once it has released the runtime's turn so a drain does not wait behind it, a tick syncs the account's server calendar (PERSO-200, `calendar_sync::poll_account`) when its `calendar_backend` is one this build runs, Graph, EWS or CalDAV: the calendar list, then each calendar's window by its delta token (on CalDAV its ctag, sync token or etags), re-baselined once a day; on a CalDAV server that does not schedule, the tick then brings the iTIP mail the mail pass stored into the calendar (`calendar_sync::apply_mailed_itip`: an attendee's reply onto the organizer's copy, an organizer's update or cancellation onto the attendee's) and syncs again when it changed a copy (PERSO-348).
It runs off the reactor, as the mail body does, and under one lock per account that `calendar.rebuild`, `event.create`, `event.update`, `event.cancel`, `event.delete` and `event.respond` take too, so two syncs of one account never read the same token side by side.
A sync that moved the cache publishes `calendar.changed` `{account}` beside the tick's `sync.completed`; a joiner publishes neither, since the tick's runner publishes both once.
A token without the calendar scope is skipped with a debug line, because the `calendar:<name>` health check already prompts for the re-login, and any other failure is a warning in the log: the tick reports the mail pass, never the calendar.
An `ews` or `caldav` account whose `[accounts.ews]` or `[accounts.caldav]` lacks a field syncs nothing, with the sentence naming that field, as does one whose stored password is missing, with the command that stores it; one whose password the server refused is held by the login gate as the IMAP login of the same user and password is, 2, 10 and then 60 minutes, and reported by its `calendar:<name>` health check; an account with no mail server and a calendar backend (PERSO-318) ticks for its calendar alone, running no drain and no mail pass.
The calendar is polled at the tick's own pace, the scheduler's `sync_interval_secs`, the watcher's arrivals and the clients' syncs; Graph webhooks would need a public endpoint (`.agents/plans/calendar.md`, D11).

### Answering an invitation

`event.respond` is an operation in the same journal as `calendar.rsvp`: `operation.status` and `operation.finished` say where an interrupted answer stopped.
On a server event it connects the account's backend, looks at its cancel token, sends the answer (Graph's `accept`, `tentativelyAccept` or `decline`, with the comment and `sendResponse`), then syncs the account's calendar at once under the account's calendar lock, so the answer is in the cache before the operation settles; a failure of that sync is logged and leaves the answer standing.
On an invitation mail's event (`imip:<row_id>`) it is `calendar.rsvp`'s iMIP reply through the durable outbox, with the comment after the reply's body; `send_response: false` is refused there, because nothing but the reply mail records an iMIP answer.
A reply the organizer's server deferred waits in the outbox and settles the answer with the organizer under `queued`, which no client reads as a failure; one parked or refused fails an invitation mail's answer, which nothing else records, and on a CalDAV server that does not schedule only names the organizer under the answer the server holds (PERSO-348).
A sign-in without the calendar scope is refused before the operation starts, with the re-login prompt and no call to the server.
Every answer that went through publishes `calendar.changed`.

### Creating an event

`event.create` (PERSO-255) is an operation in the same journal, which a daemon restart forgets: nothing is replayed, since a new event sends mail to people.
It answers its `transaction_id` with the operation id before any server call, and mp's clients send an id of their own from the first try, so a retry after a vanished operation or a lost answer carries the same one, which Graph keeps on the event and dedups: an unchanged repeat answers the event the first create made, and a changed one patches it.
Before it posts, the operation looks for a cached event carrying that transaction id: one that matches the create's fields settles the operation without a server call, and one the retry changed is patched to match them, the way Graph's changed repeat is.
Otherwise it connects the backend, looks at its cancel token, posts the event, writes the server's answer into the cache under the account's calendar lock and syncs the account at once; a failure of that sync is logged and leaves the event standing, and `calendar.changed` follows.
Nothing is written to the cache before the server answers, so a refusal the daemon could not predict (a calendar whose access changed) shows no event Graph does not hold.

### Free/busy

`calendar.freebusy` (PERSO-255) is a client-scoped operation in the same journal: the close of the connection that asked cancels it, so a form that closed or a CLI that was interrupted leaves nothing running.
It resolves the range, the slot length and the addresses (the account's own first) before the operation starts, then connects the backend and asks Graph's `getSchedule`, racing the call against its cancel token; it writes nothing, takes no account lock and publishes no event, and its result is the schedules.
An address outside the organisation answers its own error inside the result, which is no failure of the operation; a 403 is the re-login prompt, any other refusal the operation's failure with Graph's code.

### Changing, cancelling and deleting an event

`event.update`, `event.cancel` and `event.delete` (PERSO-255) are operations in the same journal, and nothing replays them after a restart either.
An update sets fields to values, so a client whose operation vanished sends it again safely; a cancel or a delete of an event the server no longer holds (404) counts as done, the rule a delete of a mail already gone from its folder follows; on a CalDAV server that does not schedule such a cancel names nobody under `notified`, since mp mailed no cancellation (PERSO-348).
A retry of a cancel or a delete that already took the event out of the cache counts as done too: the removal writes a row into `calendar_removed_events` in the same transaction, kept seven days, and the retry settles with that row's result before any server call, while an id the cache never held is still refused.
Each reads the cached event before the operation starts, refuses there what the user may not do, then connects the backend, looks at its cancel token and sends the change.
The server's answer goes into the cache under the account's calendar lock, the updated event upserted and a cancelled or deleted one removed, then the account syncs at once; a failure of that sync is logged and leaves the change standing, and `calendar.changed` follows, which also moves the reminders.

### The reminders

One task beside the account runtimes fires the calendar reminders (PERSO-255, `src/daemon/reminders.rs`); it opens each reminding account's store, takes no engine lock, and stops with the draft watcher.
It computes, for every account with a calendar backend and a store, the due minute (start minus the event's reminder setting) of each event of the coming fifteen days, fires what fell due, records it in the store's `calendar_reminders` table, and sleeps until the next due minute or snooze end, at most a minute of real time, so a laptop that slept past a reminder catches up within a minute of waking.
Every `calendar.changed` the daemon publishes wakes it at once, as does a dismissal or a snooze, so a moved event or a new one reminds at its new minute.
A firing is one `calendar.reminder` to every client with the presenter of that moment (`CanonicalState::presenter`: the most recently bootstrapped desktop app's connection, else the most recently bootstrapped TUI's), and an info line in the log naming the event, the presenter's kind and its connection id.
A reminder that leaves the pending list without a decision (its event cancelled, declined, hidden or its reminder turned off), or comes back to it without a firing (its calendar shown again), is announced with `calendar.reminders_changed`.
A dismissal or a snooze on a backend that serves `server-reminders` reaches the server on a thread of its own after the command answered, and a failure is a warning in the log beside the local record, which stands.
The table survives `calendar.rebuild`, and a store rebuilt for a new schema version carries it over, so neither fires a reminder again.

### New-mail notifications

Each ready account with a server runs an arrival runner beside its blocked-senders runner and its hook runner (PERSO-186, `src/daemon/runtime/arrival_runner.rs`).
A tick queues on the runtime the inbox messages its pass inserted above the mailbox's previous top (IMAP) or above the newest message the account held (Graph), so a first sync, a backlog drain and a renumbered mailbox queue nothing.
A message that was such an arrival at the pass that first failed to write it, refused by the server or unwritable, is queued by the pass that writes it, once, although the top or the newest date has moved past it by then (PERSO-335, `ingest_failures.was_arrival`); one that was backlog when it first failed, and one whose failure a build before the column recorded, stays unannounced.
The runner waits until the blocked senders and, for an account with hooks, the mail hooks report that tick done, since either may move a message to Junk, then reads each queued row again and keeps the ones still unread in the Inbox and from neither a blocked sender nor the account's `default_from` address (`src/daemon/arrivals.rs`).
What survives is one `mail.arrived` to every client with the presenter of that moment, elected as a reminder's is, and an info line `[arrivals] <account>: N new message(s) (presenter ...)` in the log; a tick whose mail was all filtered out logs at debug level only.
A hook that runs long holds its tick's notification back for as long, its `timeout_secs` at most.
A pass a client asked for with `--mailbox` while the account's runtime is up hands its new inbox mail to that runtime, which queues it and wakes the judges and the arrival runner through its judging record, as a tick does; the completed-tick record the scheduler measures from stays put, so the pass neither delays the next tick nor cancels the startup one, and a pass that announced nothing wakes nobody; a dry run and the first sync of an account announce nothing.
A configuration reload or a daemon restart while a tick's mail waits for the judges drops that tick's notification, since the queue retires with the runtime and the mailbox's top has already moved past the mail; announcing it unjudged would notify about mail a blocked sender's move is about to take to Junk, which is worse than a missed notification.

## Mail hooks

A hook runs a command once for every message that arrives in a mailbox after the hook was first seen and passes the hook's `match` table (#0135).
Hooks are per account, in `config.toml`:

```toml
[[accounts]]
name = "assistant"
# ...

[[accounts.hooks]]
name = "pi-remote"              # letters, digits, - and _; unique within the account
mailbox = "INBOX"               # a role or a configured server name; default "inbox"
exec = ["/home/me/.local/bin/pi-remote"]   # argv, no shell; ~ is expanded in the first element
timeout_secs = 60               # default 60; the command is killed after it

[accounts.hooks.match]          # every criterion given must pass; at least one is required
authenticated_from = ["me@example.org", "me@work.example"]
authserv_id = "mx.google.com"   # required with authenticated_from
accept_spf = false              # default; true also accepts an SPF pass (see below)
to = ["assistant+pi@gmail.com"] # To, Cc or Delivered-To, exact, +tag included
subject = "^\\[pi\\]"            # a regular expression on the decoded subject
headers = { "X-Task" = "^yes$" }  # header name to a regular expression
```

Nothing watches `config.toml` yet, so a hook added or edited by hand takes effect at the next `mp daemon restart` or `config.reload`, which `mp config open` sends when its editor changed the file.

**The sender check is the one to get right**, because a hook may run anything with the user's rights and `From:` alone proves nothing.
`authenticated_from` passes only when `From:` carries exactly one address, that address is on the list, and the *topmost* `Authentication-Results` header carries `authserv_id` and records a DKIM pass whose signing domain is exactly the `From:` domain.
An SPF pass whose envelope-sender domain is the `From:` domain counts too only with `accept_spf = true`, because an SPF record that includes a shared platform passes SPF for every customer of it: `spf.protection.outlook.com` covers every Microsoft 365 tenant.
A domain whose provider does not sign with the domain's own DKIM key (a Microsoft 365 tenant without custom DKIM signs as `<tenant>.onmicrosoft.com`) therefore fails until that is set up, and `mp hooks test` says so.
The receiving server prepends its own header above everything the message arrived with, so a forged one never reaches the top, and a verdict from another hop (a forwarder, or Exchange Online, which writes no authserv-id) is not trusted.
Exact domain equality is stricter than DMARC's relaxed alignment on purpose: a department's `xyz.tum.de` server cannot vouch for a `tum.de` address.
Two limits follow from the design.
`authserv_id` must name a server that stamps every message it accepts, as Gmail does, since on a server that stamps nothing the topmost header is whatever the sender wrote.
And a pass proves the domain, not the local part, so the check trusts the sending domain's provider not to let one user send as another, which is the model DMARC rests on.
`mp hooks test <hook> <selector>` shows every criterion's verdict for a stored message, which is how to check a new hook before trusting it.

**Once per message, and never for old mail.**
The cursor lives in `<account_dir>/hooks-state.json`, outside the store, because the store is a cache a schema bump rebuilds.
It counts in server UIDs under one UIDVALIDITY.
A hook seen for the first time, or whose mailbox changed, is armed at the mailbox's current top, so nothing already there fires; a hook removed from the configuration forgets its cursor, so adding it back arms it afresh.
A renumbered mailbox (a new UIDVALIDITY) re-arms the hook at the new top, and whatever arrived during the renumbering does not fire; the log says so.
The cursor never passes the store's arrival mark, so a message that lands out of UID order is still considered, and the last 512 Message-IDs a hook fired for are remembered, so a message moved out and back in under a new UID does not fire twice.
The claim is written before the command starts: a daemon that dies mid-run loses that run rather than repeating it, and `mp hooks replay` is how to run it again.

**What the command gets.**
Its working directory is the home directory, and it inherits the daemon's environment plus `MP_HOOK_NAME`, `MP_HOOK_ACCOUNT`, `MP_HOOK_MAILBOX`, `MP_HOOK_MESSAGE_ID`, `MP_HOOK_SELECTOR`, `MP_HOOK_DIR` and `MP_HOOK_REPLAY` (`1` or `0`).
A daemon started on demand inherits the environment of whatever command started it, so a hook should set its own `PATH` rather than rely on one.
`MP_HOOK_DIR` is a private temporary directory holding `message.eml` (the raw message), `message.md` (the Markdown rendition `mp mail show` prints), `attachments/` and `message.json`; the daemon deletes it when the command exits, so the command copies what it wants to keep.
Stdin carries the same JSON as `message.json`:

```json
{"hook", "account", "mailbox", "uid", "message_id", "selector",
 "from", "authenticated_sender", "to", "cc", "reply_to", "subject", "date",
 "headers": [{"name", "value"}], "text",
 "dir", "eml_path", "markdown_path",
 "attachments": [{"name", "size", "inline", "path"}], "replay"}
```

`selector` and `MP_HOOK_SELECTOR` name this copy of the message: when its mailbox holds a second copy of the Message-ID, they end in the copy's UID, `mp://<account>/<mailbox>/<key>/<uid>`, as `mp mail list` prints it, so a command the hook runs on the selector acts on this copy.
`attachments` lists the body's inline images too, `inline: true`, so a hook that wants only the files the sender attached skips those.

The command's stdout and stderr are captured, so it must not leave a background child holding them open, or the daemon waits for that child until the timeout: redirect a detached child's output, or use a launcher that closes it.
Commands of one account run one at a time, so a slow hook delays the next.

**Logs and CLI.**
Every scan and run logs a `[hooks]` line: armed, did not match (with the failing criterion), matched but already fired, and `exit N`, `timed out after Ns` or `did not start` with the tail of stderr; `mp daemon logs | rg hooks` follows them.
`mp hooks list` prints each account's hooks with the cursor and the last run, `mp hooks test` is the dry run above, and `mp hooks replay <hook> <selector>` runs the command now, in the daemon, behind the same `match` table, without moving the cursor.
The `hook.*` methods behind them are in [daemon-protocol.md](daemon-protocol.md#the-hook-family).

## The undo-send hold

The hold (`SND-04`) is the daemon's since P6-U2, in `src/daemon/hold.rs`.
A held send is an operation with a deadline: `send.draft` and `send.approved` answer their `{operation_id, held: true}` at once, a tokio task publishes one `send.hold_tick` a second, and the work the operation would have started immediately runs when the window elapses.

The window is `email.send_hold_secs` (default 20), read by the daemon rather than passed by a client: `hold` is a boolean on the wire, so a caller that passes nothing bypasses the hold and `mp draft send` / `mp draft send-approved` keep sending immediately with no client code (`ANO-7`).
A zero window arms nothing, publishes nothing and sends at once, which is #0090's own opt-out.

One hold ends exactly once, whichever way it ends: the scheduler's table is the authority and both the fire and the cancel *remove* the row under one mutex, so a cancel that arrives while the timer is waking wins or loses cleanly and the loser does nothing.
That is also why the timer task needs no cancellation token.
Cancelling settles the operation the send answered with as `cancelled`, so `operation.status` agrees with the `send.hold_cancelled` event, and the draft is left `approved` with its file on disk.

**When the last client disconnects, the daemon cancels every hold.**
This is the plan's own rule and it is what killing the TUI did before the hold moved; it runs in the connection loop, after the unsubscribe, when `CanonicalState::subscriber_count()` reaches zero, and it logs how many sends it cancelled.
It is deliberately not a cancel scope: `send.*` is durable, so a hold whose *own* client closed its window while another client watches still fires, and losing a confirmed send to a closing socket is the failure the durable outbox exists to prevent.

A shutdown reaches the same holds at its step 2 and for the same reason, so the two rules never disagree: whichever comes first, the window ends with a `send.hold_cancelled` and a draft that is still `approved`, and the daemon that is leaving finds nothing left to cancel when the last connection drops.

A client that connects while a window is running finds the hold in its own `state.bootstrap`, in the snapshot's `holds` array, as the very object `send.hold_status` answers: a GUI launched mid-countdown renders the remainder and can press `U` on it without a second query.

## Logs

**The daemon's own log is `<data_dir>/logs/mailypoppins-YYYY-MM-DD.log`**, the ordinary structured log, and every daemon line there is prefixed `[daemon]`.
It is what `diagnostic.log_path` answers, what `mp daemon logs` reads, what `sf` in the TUI opens (`INT-02`, `OBS-05`) and what a support bundle's `log.txt` carries.
Filter a startup with `rg '\[daemon\]' <data_dir>/logs/mailypoppins-*.log`.

`<data_dir>/logs/daemon.log` is **not** that file and is not where the daemon logs.
It is only where `mp daemon start` points a detached child's stdout and stderr, opened in append mode, so it holds whatever the process wrote outside the logging framework, a panic among them, and it is empty for a daemon started in the foreground.
The exit-4 diagnostic prints both, since the reason is usually in the structured one and an early crash lands in the other.

The directory is capped (`crates/mp-core/src/logfile.rs`): every process moves to a fresh file when the UTC date changes or its file reaches 20 MB (`mailypoppins-YYYY-MM-DDTHHMMSSmmm.log`, which sorts after the day's first file), and each time one opens a file the oldest dated files are deleted until the rest fit in 200 MB.
`daemon.log` is emptied at the same moment once it is past 10 MB.
Records below `INFO` are kept only for this workspace's own crates, since a dependency's `DEBUG` trace (html5ever's tree builder, one line per token of every rendered message) is what used to fill gigabytes.

A line of the structured log is `2026-09-21 19:05:20.081 [INFO] [(thread) target: ]message`, the simplelog `WriteLogger` `crate::config::init_logging` installs; the thread id and the module path appear at `DEBUG` and below only, which is what that writer's level-dependent formatting produces.
`src/timing.rs` is a producer of `[TIMING]` lines in that same file and not a second format.

## Diagnostics

Three commands under `mp daemon`, all three reaching a running daemon and none of them starting one: a command that reports on a daemon must not conjure the thing it reports on.
All three print the two lines `mp daemon status` prints when nothing answers, and exit 1:

```text
✗ no daemon running
  start one:  mp daemon start
```

`mp daemon health [--json]` prints a verdict line, a labelled block, one line per account and one line per check prefixed `✓`, `⚠` or `✗`.
Every check `ok` is `✓ daemon healthy` and exit 0; a warning is `✓ daemon healthy, 1 check needs attention` and still exit 0, because a lock held elsewhere is a normal state of this machine; any failure is `✗ daemon unhealthy, 1 check failing` and exit 1, so a script running this as a probe learns something.
The checks are `config_loaded`, `store_open`, `socket_owner`, `log_writable`, one `account:<name>` per configured account and one `calendar:<name>` per Graph calendar account; `docs/daemon-protocol.md` fixes what each one means.
`config_loaded` re-reads the file on disk rather than reporting the live snapshot, which is why a `config.reload` refused with `-32007` leaves it failing while the daemon keeps serving the configuration it has.
A file that loads but carries a key the load ignores, anywhere in it, makes `config_loaded` a warning whose detail names each key and its account (PERSO-118).
A role folder `config.toml` names (`[accounts.mailboxes.archive] server = "Archive"`, and the same for inbox, sent, drafts, trash and junk) that the server's last listing lacks makes the account's check a warning naming the folder, for example `the server does not list the archive folder 'Archive' that config.toml names; a move into it fails until the folder exists again or config.toml names another` (PERSO-390).
Such a move is refused by the server and rolled back at its first attempt, the message back in the folder it came from, rather than retried for its whole budget; the sync outcome counts it among the mutations rolled back and `mp daemon logs` has the server's words.

`mp daemon logs [--lines N] [--level L] [--json]` prints the tail of the structured log and **nothing** around it, because a header would end up in every `mp daemon logs | grep`.
`--lines` defaults to 200 and above 5000 is refused naming the cap; `--level` is a minimum and takes `trace`, `debug`, `info`, `warn` or `error`.
A line the format does not explain is printed whole and survives a `--level` filter: those lines are what a crash looks like.

`mp daemon support-bundle [OUT] [--no-redact]` writes a **directory** of five files - `config.toml`, `daemon-status.json`, `health.json`, `log.txt`, `version.txt` - and reports what it did:

```text
✓ wrote /home/alice/.local/share/mailypoppins/support-bundle-20260921-194933-410
  files:      5
  redactions: 5
```

It is a directory and not an archive because this tree links neither `tar` nor `flate2`; a user who wants one attachment runs `tar czf bundle.tar.gz <the directory>`.
`OUT` is made absolute against the shell's working directory before it crosses the socket, and the default lands under the data directory.

Redaction is on by default and is two passes: the keys `password`, `client_secret`, `access_token`, `refresh_token` and any `*_secret` or `*_token` in `config.toml` decide what is a secret, and every value so identified is then struck from **every** file of the bundle, `log.txt` included, because a library that logged a credential did not know it was one.
The replacement is the literal `<redacted>` and the key stays, so a reader sees that a password was set.
Email addresses and OAuth2 client ids stay verbatim: a bundle without them is useless and neither is a credential.
`secrets.enc` and `tokens/` are never copied, redacted or not, because ciphertext is still a credential.
`--no-redact` copies every value verbatim and says so on the line where the count would have been - `  redactions: none, --no-redact was given` - never a `0`: a bundle full of credentials must not look like any other bundle.

The daemon re-evaluates its checks when an account runtime reports, when a `config.reload` happens or is refused, and every 60 seconds as a safety net, and publishes `diagnostic.check_changed` for a check whose **status** moved, or whose **detail** moved under a `warn` or `fail`.
The TUI lands each one as an entry in its activity ring (`sl`), at the level the status maps to, and never on the status line: a check the user did not ask about may not overwrite the sentence his own last action put there.

## Recovery

A stale socket after a crash needs no intervention.
`mp daemon start` probes the path while it holds the start lock and removes the socket only on `Stale`, and `mp daemon run` does the same before it binds.
`mp daemon stop` sweeps one too when nothing answers.

A `daemon.pid` naming a dead or recycled process is harmless, because nothing locks on it and nothing signals it.
It is read for exactly one purpose, `cleanup` at shutdown, which unlinks it only while it still names the exiting instance.
The pid that gets signalled comes from `daemon.json`: the `SIGTERM` fallback in `stop` uses it, and only after the socket has already answered a `daemon.status`, which proves a daemon is there to signal, and `restart` polls it to watch the previous instance go away.
A `daemon.json` left behind by a crash is overwritten by the next start.

An unsafe socket is the case that needs a human.
`mp daemon run` refuses to bind and names the reason, `mp daemon start` refuses to remove it, and neither will guess.
The fix is to look at what is at `<data_dir>/runtime/daemon.sock`, move it aside, and start again; the message says so and reports the mode or the owning uid it found.
A socket at the wrong mode is the interesting instance, because it means another user may be able to reach the daemon.

A daemon that answers `daemon.status` but not `daemon.stop` is wedged, and `stop` already falls back to `SIGTERM`, which runs the same eight steps from inside the daemon.
When that also fails, the command exits nonzero naming the daemon log rather than escalating to `SIGKILL` on its own.
A daemon wedged *inside* the sequence is the case `--timeout-secs` covers: the grace is the daemon's own ceiling on step 5, and the command's timeout is the ceiling on everything after it.

## Test-only environment hooks

Twenty-one environment variables exist for the contract tests and for the migration.
None of them has a flag, and none appears in `mp --help`.

`MAILYPOPPINS_DAEMON_AUTOSTART=0` turns on-demand starting off, leaving the exit-4 diagnostic in its place.
It is not test-only either: it is what an operator debugging a daemon that dies as fast as it is started wants, and what a test that has to observe "nothing is listening, and nothing appeared" needs.
`0`, `false`, `no` and an empty value disable it; anything else, and being unset, leaves it on.
Its name is `mailypoppins::daemon::client::AUTOSTART_ENV`.

`MAILYPOPPINS_DAEMON_AUTOSTART_TIMEOUT_MS=<n>` sets the whole auto-start budget, readiness wait and connect retry together, which defaults to 5000 ms.
Unset, unparseable or zero means the default, as with the daemon's other numeric hooks: a client may not refuse to run over an environment variable it did not understand.
It exists because a test of "it gives up after the bound" would otherwise cost five seconds each time; `tests/daemon_autostart.rs` runs its failure cases at 800 ms.
Its name is `mailypoppins::daemon::client::AUTOSTART_TIMEOUT_ENV`.

`MAILYPOPPINS_DAEMON_REQUIRE=1` makes a command that answered from its own process exit 1 saying so, instead of producing output a parity comparison would credit to the daemon.
The check sits at the single client entry point, so it cannot drift away from what actually routes: `client_session` records that it handed out a connection, and the end of the run refuses to be silent when nothing did.
A command on the no-daemon list fails immediately with a different message, because asking one of those to prove it routed is a mistake in the test rather than a failure of the command.
It cannot catch a run that leaves through `std::process::exit` or through an error, neither of which returns to the check; every migrated command returns normally, and a command that failed proves nothing about routing anyway.
Its name is `mailypoppins::daemon::client::REQUIRE_ENV`, and `DaemonFixture::mp_routed` in the parity harness is what sets it.

`MAILYPOPPINS_DAEMON_FAIL_START=1` makes `mp daemon run` exit nonzero after logging is initialised and before the socket is bound, so `mp daemon start` has a deterministic dead child to report.
The hook sits at that exact point on purpose: a forced failure leaves nothing on disk to clean up.
It is what pins the exit-4 diagnostic in `tests/daemon_lifecycle.rs`.

`MAILYPOPPINS_DAEMON_FAKE_READY_AFTER_MS=<n>` flips every configured account to `ready` `n` milliseconds after the **first** `state.bootstrap`, committing one change per account in `config.toml` order.
Phase 3a starts no account runtimes, so nothing else would ever report readiness and the snapshot would never converge by event.
The countdown starts at the bootstrap rather than at daemon startup, so a client that bootstraps cannot lose the race against it and no test has to sleep to win it.
A daemon with the hook set starts no account runtimes, as in Phase 3a: a runtime's own report and the health check it refreshes would otherwise reach the stream before or after the hook's `ready` depending on load, and `daemon.status` lists no accounts for the same reason it does in any daemon without runtimes.
It is what pins the readiness event in `tests/daemon_bootstrap.rs`, and its name is `mailypoppins::daemon::state::FAKE_READY_ENV` so the test and the daemon cannot drift apart.

`MAILYPOPPINS_DAEMON_FAKE_EVENT_BURST=<n>` commits `n` mailbox-count changes against the first configured account after **every** `state.bootstrap`, with mailbox slugs `burst-<i>` from a counter that starts at `0` and never restarts for the life of the process.
Phase 3a commits no change on its own, so nothing would otherwise fill a connection's outbound queue and the coalescing, cap and resync paths would be untestable.
The slugs are distinct on purpose, so no two of the changes coalesce, and they name mailboxes no account has, so a burst fills queues without moving the snapshot a second client takes.
The changes are committed off the bootstrap's own path and after its revision was captured, so no bootstrap's latency includes them and every burst revision is above the one it reported.
With no configured account there is nothing to commit against and the hook does nothing.
It is what pins the backpressure cases in `tests/daemon_events.rs`, and its name is `mailypoppins::daemon::state::events::FAKE_EVENT_BURST_ENV`.

`MAILYPOPPINS_DAEMON_FAKE_SYNC_OUTCOME=<json>` commits one `sync.completed` outcome per element of a JSON array after **every** `state.bootstrap`, in array order, against the first configured account.
A bare object is read as an array of one.
A test daemon runs no real sync (the scheduler's startup tick needs a server, and a test account has none), so nothing would otherwise publish an outcome and every assertion about one arriving over the socket would be vacuous.
Each element's `account` is ignored and replaced by the configured name, and every other field travels verbatim, `severity` included, so a test can pin a severity no fake sync could produce.
The outcomes are committed off the bootstrap's own path and after its revision was captured, so every one of them lands above the revision the bootstrap reported.
Unset, empty, unparseable, or with no configured account it does nothing.
It had a second gate until P5-U8, the account-runtimes opt-in, and lost it with the variable.
It is what pins the socket cases in `tests/daemon_sync_outcome.rs`, and its name is `mailypoppins::daemon::sync_outcome::FAKE_SYNC_OUTCOME_ENV`.

`MAILYPOPPINS_DAEMON_FAKE_CALENDAR=<json>` serves every account whose `calendar_backend` is not `none` from an in-memory calendar server (PERSO-200), so the calendar sync, the views, `event.respond`, `event.create`, `event.update`, `event.cancel`, `event.delete` and `calendar.freebusy` run without a tenant; one server per account lives as long as the daemon, so a write survives into the next sync.
Its value is a JSON object, every key optional: `calendars` and `events` are the server's contents in the model's serialisation, each rewritten to the account it serves, `log` a file the fake appends one JSON line `{event, response, comment, send_response}` to per answer, `write_log` a file it appends one JSON line per write to (a `RecordedWrite`, tagged by `call`: `create`, `update`, `cancel`, `delete`, `dismiss_reminder`, `snooze_reminder`), `missing_scope` makes every call fail as a token without `Calendars.ReadWrite` does, `features` the `CalendarFeature` words `calendar.list` reports for the account (none when absent), `series` the series (`SeriesInfo`, each master with it) the server holds, which every baseline reports resolved and a write to a master's id reaches (a create with a rule makes one, its occurrences named by the master's id and their date; a sync after a change to a series reports it and every occurrence again, never an occurrence that left it, as Graph's delta does), `message_events` maps a mail's Graph id to the event `message.invite` names, and `free_busy` maps an address to its busy blocks (`ScheduleItem` `{start, end, status, subject?, location?}`), which `calendar.freebusy` answers with their view, any other address having no free/busy (`Proxy web request failed (5016)`).
A daemon reads it at every calendar call, so each sync starts from the spec's contents and the cache does the remembering.
Unset, empty or unparseable it does nothing.
It is what pins `tests/daemon_calendar_slice.rs` and `tests/daemon_freebusy_slice.rs`, and its name is `mailypoppins::calendar_backend::fake::FAKE_CALENDAR_ENV`.

`MAILYPOPPINS_DAEMON_FAKE_CLOCK_SPEED=<n>` runs the reminder task's clock `n` times faster than real time from the daemon's start (PERSO-255), so a snooze of a minute ends within a second at `60`; the calendar window and every other clock of the daemon stay real.
Unset, unparseable, `0` or `1` means the real clock.
It is what pins `tests/daemon_reminder_slice.rs`, and its name is `mailypoppins::daemon::reminders::FAKE_CLOCK_SPEED_ENV`.

`MAILYPOPPINS_DAEMON_FAKE_COMMIT_HOLD=<dir>` holds a worker at its commit point, the check immediately before the write a cancel must prevent, so a test can put an `operation.cancel` between the work that prepares a write and the write itself.
With the hook set, the worker creates `<dir>/<method>.held`, waits until its operation is cancelled or ten seconds have passed, and records its verdict as `<dir>/<method>.dropped` or `<dir>/<method>.committed` before it acts on it, so a test reads the decision instead of sleeping to guess it.
Unset or empty it does nothing.
It is what pins the cancel-at-commit cases in `tests/daemon_sync_slice.rs`, `tests/daemon_send_slice.rs` and `tests/daemon_admin_slice.rs`, and its name is `mailypoppins::daemon::state::FAKE_COMMIT_HOLD_ENV`.

`MAILYPOPPINS_DAEMON_FAKE_OPEN_HOLD=<dir>` holds the first open of an account's store before its integrity check for as long as `<dir>/<account>.hold` exists, after creating `<dir>/<account>.held`, so a test can keep one account `opening` while another is `ready` (PERSO-109); a test store's check takes a millisecond where a large store's takes seconds.
The account is the name of the directory the store file sits in, a hold is let go after thirty seconds whatever the file says, and unset or empty the hook does nothing.
It is what pins `tests/daemon_store_opening.rs`, and its name is `mailypoppins::store::FAKE_OPEN_HOLD_ENV`.

`MAILYPOPPINS_DAEMON_FAKE_GATE_DELAY_MS=<n>` makes the daemon wait `n` milliseconds each time before the login gate reads the secrets backend and `login-holds.json`: at its start, at the reload that brings its first configuration and after a `config.reset_secrets` (PERSO-309).
Reading the kept refusals takes far less than a connect and a login, so a daemon that started its account runtimes before it read them would still send no refused password in a test; with the read made slow it does, and the test sees the login.
Unset, unparseable or zero it does nothing.
It is what pins `a_restarted_daemon_reads_its_kept_refusals_before_its_first_login` in `tests/daemon_diagnostics.rs`, and its name is `mailypoppins::daemon::lifecycle::FAKE_GATE_DELAY_ENV`.

`MAILYPOPPINS_DAEMON_FAKE_OPERATIONS=1` registers one extra method, `test.operation`, so a client can start, watch and cancel a long-running operation.
Its params are `{"steps": u64, "step_ms": u64, "scope": "durable"|"client_scoped", "fail_at": u64|null}`; it answers immediately with `{"operation_id": str}` and reports `steps` times, `step_ms` apart, before succeeding with `{"steps": steps}`.
A non-null `fail_at` of `k` fails with `-32603` and `{"failed_at": k}` after the `k`-th report instead of continuing, and a cancelled operation's worker stops before its next report.
Phase 3a has no real long-running method - sync, auth and the rebuilds all arrive in Phase 5 - so without the hook the whole wire half of the operation contract would be untestable until then.
`scope` is the one parameter a real method would not take: a real one passes its own `MethodSpec`'s `cancel_scope`, and one test method has to cover both halves of the disconnect contract.
The method is registered only when the hook is set, so a daemon nobody armed it on neither serves nor advertises it.
It is what pins the wire cases in `tests/daemon_operations.rs`, and its name is `mailypoppins::daemon::operations::FAKE_OPERATIONS_ENV`.

`MAILYPOPPINS_DAEMON_WATCH_POLL_MS=<n>` and `MAILYPOPPINS_DAEMON_WATCH_DEBOUNCE_MS=<n>` set the watcher's poll interval and its debounce, which default to 1000 ms and 300 ms.
Unset, unparseable or zero means the default, as with the readiness hook.
Both exist because a test that waited for a real poll plus a real debounce would cost 1.3 seconds per assertion and the draft contract makes a lot of them; the sandboxes in `tests/daemon_draft_watch.rs` run at 25 ms and 100 ms.
Their names are `mailypoppins::daemon::watch::WATCH_POLL_ENV` and `WATCH_DEBOUNCE_ENV`, so the test and the daemon cannot drift apart.

`MAILYPOPPINS_DAEMON_HANDLE_TTL_MS=<n>` sets how long a materialised handle lives, which defaults to 600000 ms (ten minutes).
Unset, unparseable or zero means the default, as with the watcher's two hooks: a daemon may not fail to start over a stray variable.
It exists because a test of "an expired handle is no longer releasable" would otherwise cost ten minutes; `tests/daemon_handles.rs` runs its sandboxes at 60000 ms and its one expiry case at 400 ms.
The lifetime is read once, at startup, so a handle cannot be minted under one lifetime and released under another; its name is `mailypoppins::daemon::handles::HANDLE_TTL_ENV`.

`MAILYPOPPINS_DAEMON_IDLE_EXIT_MS=<n>` sets how long a daemon on a profile waits with no client before it stops, which defaults to 60000 ms (a minute, PERSO-176).
Unset, unparseable or zero means the default, and the default profile's daemon never stops on its own, hook or not.
It exists because a test of "a profile's daemon stops after its last client leaves" would otherwise cost a minute; `tests/cli_profile.rs` runs it at 300 ms.
It is read once, at startup; its name is `mailypoppins::daemon::lifecycle::IDLE_EXIT_ENV`.

`MAILYPOPPINS_IMAP_SILENCE_MS=<n>` sets how long an IMAP command may wait on a connection that sends nothing, which defaults to 120000 ms (two minutes, PERSO-394).
Unset, unparseable or zero means the default; it is read as each connection opens.
It exists because a test of "a server that goes silent does not wedge the account" would otherwise cost two minutes per silence; `tests/daemon_imap_silence.rs` runs at 1500 ms.

`MAILYPOPPINS_DAEMON_ROWS_CHUNK_BYTES=<n>` sets the byte budget of one `message.list_stream` chunk, which defaults to 1048576 (1 MiB).
Unset, unparseable or zero means the default, as with the hooks above.
It exists because a test that streams several chunks would otherwise seed thousands of rows per mebibyte; `tests/daemon_list_stream.rs` runs at 16384 and 1024 bytes.
It is read once, when the method is registered at startup; its name is `mailypoppins::daemon::methods::message::ROWS_CHUNK_BYTES_ENV`.

`MAILYPOPPINS_DAEMON_SERVICE_DRY_RUN=1` makes `mp daemon install-service` and `mp daemon uninstall-service` render, write and remove the service file exactly as usual and run no `systemctl` and no `launchctl`.
The command still prints the lines it would have run, plus `  dry run: MAILYPOPPINS_DAEMON_SERVICE_DRY_RUN is set, nothing was run`.
It is what keeps `tests/daemon_service.rs` off the developer's own user session: twenty of its twenty-three rows write into a `TempDir` and never reach a service manager at all.
Its name is `mailypoppins::daemon::service::DRY_RUN_ENV`.

`MAILYPOPPINS_DAEMON_SERVICE_OS=linux|darwin` selects which half of the login service is installed; unset means this build's target OS, and an unrecognised value is an error naming the variable and the two values it takes.
It exists because the launchd half cannot be smoke-tested on the machine this project is developed on, so without it the plist would be pinned nowhere at all: with it, a Linux run renders the agent, compares it to the committed fixture and checks its XML.
Its name is `mailypoppins::daemon::service::OS_ENV`.

`MAILYPOPPINS_DAEMON_START_LOCK_HELD=1` is the internal handshake between `mp daemon start` and the `mp daemon run` it spawns: the parent holds the start lock, so the child must not block on it.
No user sets this one.

The flag-shaped ones read as set for any value other than empty, `0`, `false` or `no`; the readiness and burst hooks read as absent unless their value parses as a number, and the sync-outcome hook unless its value parses as a payload.
`MAILYPOPPINS_DAEMON_AUTOSTART` is the one that reads the other way round, being on by default.
A test that runs `mp` as a subprocess should `env_remove` every hook it does not want, or an exported one in the developer's shell will change what the test observes.

## The soak run

`tests/daemon_soak.rs` is the sustained-load half of the Phase 6 gate: client churn, a stalled client under an event burst, repeated syncs, concurrent reads, draft-watch churn, hold churn, and a mixed run of all of them ending in a `daemon.stop`.
Every row measures the daemon from the outside - `/proc/<pid>/fd`, `VmRSS`, `diagnostic.health` - takes a reading before and after, and prints what it measured.

```sh
TMPDIR=/var/tmp cargo test --offline --test daemon_soak -- --nocapture                          # ~15 s
MAILYPOPPINS_SOAK_SECS=60 TMPDIR=/var/tmp cargo test --offline --test daemon_soak -- --nocapture # the long variant
```

`MAILYPOPPINS_SOAK_SECS=<n>` makes the mixed row run for `n` seconds and multiplies every other row's counts by `n / 10`; unset means ten seconds and the short counts, which is what the ordinary suite pays.
`--nocapture` is not optional for an owner's run: libtest swallows the numbers otherwise, and the numbers are the point.
The fixture is built once per machine into `$TMPDIR/mp-soak-fixture-v1` and copied per row, so the first run of the file pays about twenty seconds for it and no later run pays anything.

The run that landed the file, its ceilings and the leak it found are in [baselines/phase6-soak.md](baselines/phase6-soak.md).

## The parity harness

Every Phase 4 slice that moves a command onto the daemon is gated on byte parity with the pre-daemon binary, and `tests/support/parity.rs` is what makes that comparison (`tests/daemon_parity_harness.rs` tests the harness itself).

`DaemonFixture::start(tmp)` boots `mp daemon run` against `tmp` used as `HOME`, `MAILYPOPPINS_DATA_DIR` and `MAILYPOPPINS_CONFIG_DIR` at once, clears the eighteen environment hooks of its `DAEMON_ENV_HOOKS` list so an exported variable cannot change an outcome, and returns once the daemon answers `daemon.status` with no account still `opening` its store.
Three of the twenty-one above are not among them: the two service hooks, because no fixture installs a login service and `tests/daemon_service.rs` sets both explicitly on every child it runs, and `MAILYPOPPINS_DAEMON_FAKE_CALENDAR`, which `tests/daemon_calendar_slice.rs` sets the same way.
The asymmetry is deliberate per hook rather than by design, and it is in PERSO-225 as a thing to decide once rather than twice.
`fixture.mp(args)` runs the client against the same root; `oracle(args, tmp)` runs the pre-daemon binary against **the same** root, so a config path in the output is the same string on both sides and the comparison stays literal instead of normalised.
`stop` kills the daemon and waits for it to be gone, and `Drop` does the same, so a panicking test leaks nothing.

The oracle binary is `$MP_ORACLE_BIN`, else `~/.cache/mp-oracle/pre-daemon/mp`, else a build of the `pre-daemon` tag into that path; the procedure and the cache layout are in [baselines/pre-daemon/README.md](baselines/pre-daemon/README.md#the-oracle-binary).
Build it once by hand before the first suite run, or the run that finds the cache empty pays 75 s for it under a lock every parallel test then waits on.

P4-U2 added the half of the harness that runs with no daemon: `mp_no_daemon(args, root)` runs the client with auto-start off, `mp_autostart(args, root, budget_ms, cwd)` runs it with auto-start on and an explicit bound, and `stop_daemon(root)` ends whatever an auto-start produced through `mp daemon stop`, because a detached daemon is nobody's child and there is no pid to signal that anyone owns.
`DaemonFixture::start_in(root, cwd)` and `fixture.mp_in(cwd, args)` give the daemon and the client different working directories, which is how a slice proves the daemon's cwd carries no meaning: start it from `/`, stand the client in a temp directory, and a relative path still resolves under the temp directory.
`fixture.mp_routed(args)` sets `MAILYPOPPINS_DAEMON_REQUIRE=1`; a slice switches its parity assertion to it the moment the command routes, and the assertion stops being a tautology.

## Path resolution is the client's

The daemon is started from wherever the machine happened to start it, so a relative path that reached it would resolve somewhere nobody chose.
The client is the process with a meaningful working directory, and it absolutises every user-supplied path before that path crosses the socket, through `mailypoppins::daemon::client::absolutise`.
Nothing is canonicalised: a destination that does not exist yet is the normal case, and following symlinks would answer a different question than the user asked.

Two places carry user paths today and both apply the rule from P4-U2 on, before either command routes:

- `mp attachment save -o`, whose default is the current directory. `mp attachment save` with no `-o` therefore prints absolute paths where it used to print `./name`; the files land exactly where they always did.
- A draft's `attachments:` entries are the exception, resolved by `send::resolve_attachment_paths` **inside the daemon** against the draft file's own directory. No attachment path crosses the wire - `send.draft` carries a selector and the daemon reads the draft itself - so there is nothing for the client to absolutise, and the daemon's own cwd is whichever directory happened to start it. A relative entry is therefore anchored to the draft rather than to the sender, which is an accepted divergence from the pre-daemon binary (`docs/parity-matrix.md` ATT-03); the anchor is a parameter of the function, so no library code reads `current_dir()`. The other visible change is that a missing attachment is reported by its full path.

## Login mode

```sh
mp daemon install-service [--force] [--check]
mp daemon uninstall-service
```

Login mode changes no socket, no protocol and no client behaviour: it only changes who runs `mp daemon run`.
The two commands are local, need no running daemon and add no wire method, because the file they write is the thing that starts a daemon.

| target | file | enabled with |
|---|---|---|
| Linux | `$XDG_CONFIG_HOME/systemd/user/mailypoppins.service`, falling back to `$HOME/.config` | `systemctl --user daemon-reload`, then `systemctl --user enable --now mailypoppins.service` |
| macOS | `$HOME/Library/LaunchAgents/dev.mailypoppins.daemon.plist` | `launchctl bootstrap gui/<uid> <plist>` |

Both files are written 0644 and both run `mp daemon run`, the foreground daemon, by the absolute path `std::env::current_exe()` resolved to.
Never `mp daemon start`: a `Type=simple` unit whose `ExecStart` forked and returned would be restarted forever by `Restart=on-failure`, and the daemon left behind would be one systemd does not own.
Both carry `MAILYPOPPINS_DATA_DIR` and `MAILYPOPPINS_CONFIG_DIR` as the installing `mp` resolved them, and nothing else: a login-started daemon inherits the session manager's environment rather than the shell's, so a user whose data directory is exported from a shell rc file would otherwise get a daemon serving a different tree than the one his `mp` talks to.
All three substituted paths are quoted where they land - `ExecStart="<mp>" daemon run` and `Environment="MAILYPOPPINS_DATA_DIR=<dir>"` with `\` and `"` backslash-escaped per `systemd.syntax(7)`, a plist `<string>` with `&`, `<`, `>` and `"` as entities - so a `$HOME` with a space in it is one argument and one whole assignment rather than two, and an `&` in a path does not make the plist unparseable.
`TimeoutStopSec` and `ExitTimeOut` are the shutdown grace plus five seconds, so the service manager cannot `SIGKILL` a daemon in the middle of the eight steps; `KillSignal=SIGTERM` and `KeepAlive {SuccessfulExit: false}` are what make a crash restart and a `mp daemon stop` stay stopped.
The macOS install also creates `<data_dir>/logs`, which `StandardOutPath` names and launchd refuses a job without.

Uninstalling disables first and removes the file second (`systemctl --user disable --now`, then the removal, then `daemon-reload`), because a reload that ran before the file was gone would re-read it; `launchctl bootout gui/<uid>/dev.mailypoppins.daemon` takes the service target rather than the path.

What the commands print, and what they exit:

| case | first line | exit |
|---|---|---|
| fresh install | `✓ wrote <path>` | 0 |
| an identical file already there | `✓ <path> is already installed`, and the enable still runs | 0 |
| a file whose content differs | `✗ … differs …--force` on stderr, the file untouched | 1 |
| uninstall | `✓ removed <path>` | 0 |
| uninstall with nothing installed | `✓ no service installed`, and nothing is run | 0 |
| `--check`, installed | `✓ service installed at <path>` | 0 |
| `--check`, installed but not the file this version writes | `⚠ service installed at <path>, but it is not the one this version installs`, then `  replace it: mp daemon install-service --force` | 0 |
| `--check`, absent | `✗ no service installed` | 1 |
| any of them on a profile | `✗ the login service is the default profile's; …` on stderr, nothing written or run | 1 |

The login service is the default profile's (PERSO-176): its unit name and file are the same on every profile, so `install-service`, its `--check` and `uninstall-service` refuse to run on one rather than replace or remove the default profile's unit.
A profile's daemon starts on demand, and the start below passes the service over for it in silence, since the unit bakes the default profile's data directory.

The service-manager lines follow the first line, indented, whether they were run or not.
A `systemctl` that is not on `PATH` is not a failure of the write - that is a container, a minimal image, or a session that is not systemd's - so the unit is written, the lines are printed to run by hand, and the command exits 0.
A `systemctl` that runs and fails is exit 1 with the file left on disk: the file is what the command owns, enabling it is what it asked the session manager for, and removing the half that worked would leave the user with neither.

An install over a file whose content differs is refused rather than overwritten, because a user may have edited it; `--force` replaces it and reports a write.
An identical file is not rewritten at all, but the enable runs again, because a user who disabled the unit by hand expects `install-service` to put it back.

An install over a daemon already answering on the socket and running outside the service hands that daemon over to the service (PERSO-219), because a service started beside it cannot bind the socket it holds and crash-loops until it stops.
When the service manager is run and the service is one `mp daemon start` would use (see below), the install registers the service without starting it (`systemctl --user daemon-reload`, then `systemctl --user enable mailypoppins.service`; nothing on macOS, where `bootstrap` is the start), prints `  the running daemon (pid N) is handed over to the service`, and then does what `mp daemon restart` does: the socket stop, `✓ daemon stopped`, and the manager's restart (`systemctl --user restart`, or `launchctl kickstart -k` / `bootstrap`), `✓ daemon started (pid M)` with the command under it.
When the install wrote the file, the service that comes up runs the new one: on Linux the registration's `daemon-reload` precedes the restart, and on macOS, where `kickstart -k` restarts the definition launchd loaded without reading the plist again, a loaded agent is booted out and the new plist bootstrapped (`launchctl bootout gui/<uid>/dev.mailypoppins.daemon`, then `launchctl bootstrap gui/<uid> <plist>`).
The daemon is the service's own when the manager names a main process for the service (`systemctl --user show -p MainPID --value mailypoppins.service`, or the top-level `pid` of `launchctl print gui/<uid>/dev.mailypoppins.daemon`) and that pid is the one the socket's `daemon.status` reports.
A re-install over the service's own daemon with the file unchanged registers the service as above and stops nothing, printing `  the service's own daemon (pid N) is running and is left as it is`.
With the file rewritten by `--force`, the same daemon is restarted the way a handover runs, under `  the service's own daemon (pid N) is restarted to run the new file`, so the new definition is the one that runs; the restart rather than a start is what covers it, since the manager may still count the service running for a moment after the stop.
A manager that cannot name a main process counts as a daemon outside the service, whose handover is `mp daemon restart`'s and safe for the service's own as well.
A registration that fails is exit 1 with the running daemon left alone; a service whose daemon never answers is exit 4, as for `restart`.
Under the dry-run hook, with no service manager on `PATH`, or with no user manager reachable, nothing is stopped and the install runs as above.

### Starting under the login service

`mp daemon start` and `mp daemon restart` ask the service manager for the daemon when the installed service file is this `mp`'s, and spawn a detached `mp daemon run` otherwise (PERSO-109).
A detached daemon started beside a systemd unit is one systemd does not own: the unit reads `inactive (dead)`, nothing restarts the daemon when it crashes, and whatever is ordered after the unit does not see it.

| platform | the service is running | the service is loaded but stopped | the service is not loaded | no user manager is reachable |
|---|---|---|---|---|
| Linux | `start` says it is already running | `systemctl --user start mailypoppins.service` | the same | detached start with a `note:` |
| macOS | the same | `launchctl kickstart gui/<uid>/dev.mailypoppins.daemon` | `launchctl bootstrap gui/<uid> <plist>` | does not arise: `launchctl` always reaches launchd |

`restart` runs the same table after its socket stop, with `systemctl --user restart mailypoppins.service` in place of the `start` and `launchctl kickstart -k` in place of the `kickstart`.
The stop returns once the old daemon has exited, a zombie included, which can be before the manager has processed that exit: systemd still counts the unit active then, and a `systemctl --user start` sent in that moment is a no-op, after which the clean exit leaves a `Restart=on-failure` unit dead and the restart fails with exit 4 (PERSO-109).
The manager's restart stops what it counts running, which for a daemon already gone only waits for the manager to notice the exit, and then starts the service in the same job.

The file is this `mp`'s when the `MAILYPOPPINS_DATA_DIR` it bakes is this run's data directory and the executable it runs is this one, symlinks followed, both read back out of the file the way `install-service` escaped them.
Another data directory's service is passed over in silence, which is what keeps a test run with a temporary data directory off the user's real unit.
A service for this data directory that runs another executable is passed over with a `note:` line on stderr naming that executable, because `restart` promises this executable's daemon and a development build restarted from `target/` would otherwise come back as the installed one.
A service whose manager is not on `PATH` is passed over with a `note:` too, and the daemon starts detached as before.
On Linux a `systemctl` binary proves no user manager is behind it (WSL without systemd, a container, a cron job with no session), so the unit is used only when `XDG_RUNTIME_DIR` is set and `$XDG_RUNTIME_DIR/systemd/private` is a socket; otherwise the start is detached with a `note:` naming which of the two was missing.
Deciding reads the file system only; the one command run before the start itself is `launchctl print` on macOS, to choose between `kickstart` and `bootstrap`.

A `start` that meets a daemon shutting down under the service, or an on-demand start whose handshake that daemon refused as shutting down, waits for it to unbind and then asks for the manager's restart rather than its start, for the reason above: the daemon unbinds before its process exits, so a `systemctl --user start` sent then is a no-op and the unit ends dead (PERSO-176).
A restart stops what the manager runs, so two clients that met the same stopping daemon must not both send one, or the second would stop the daemon the first brought up and may be using; `daemon.restart.lock` serialises them, and the holder probes the socket again before it restarts anything: a daemon that answers is the other client's, and a client that finds the lock taken waits for that client's daemon.
The desktop app, which starts the daemon through `mp daemon start`, passes the hidden `--after-stopping` flag after such a refusal, since that daemon may be gone by the time `mp daemon start` probes.

The service-manager start does not take the start lock, because the `mp daemon run` it spawns takes it itself, and then waits for the socket exactly as a detached start does; that is also why the restart above has a lock of its own.
It prints `✓ daemon started (pid N)` followed by the command it ran, indented: `  systemctl --user start mailypoppins.service` (`restart` for a restart).
A service command that fails (or cannot be run) is a `note:` on stderr naming the command, its exit status and `systemctl --user status mailypoppins.service` (or `launchctl print …`), followed by a detached start, so a `restart` that has already stopped the daemon never ends with none running; the exit code is then the detached start's.
A service that starts but whose daemon never answers is exit 4 with the same pointer, and no detached daemon is started, since it would race the service's own once that answers.

`mp daemon stop` stays the socket's under a service, because the socket stop honours `--grace-secs` and names what it cut short.
The daemon exits 0 on it, which a `Restart=on-failure` unit records as a clean stop and a `KeepAlive {SuccessfulExit: false}` agent leaves stopped, so the service ends stopped rather than failed and its enablement is untouched: it starts again at the next boot or login.
`restart` is that stop followed by the service manager's restart rather than the manager's restart alone, so `--grace-secs` keeps meaning what it means for `stop` and the stop still names what it cut short.
On-demand auto-start by an ordinary `mp` run, the TUI's reconnect included, takes the same route as `start`, printing nothing into the command's output, so a TUI left open across a `mp daemon stop` brings the service back rather than a detached daemon beside it (PERSO-219).
Its service-manager command gets no terminal: stdin is null and stdout and stderr are captured, so a failing `systemctl` or `launchctl` writes nothing into the command's output or onto the TUI's raw-mode screen, and what it printed goes into the `note:` the client logs before the detached start; `mp daemon start`, `restart` and `install-service` leave the manager's output on the terminal.

`tests/daemon_supervised_start.rs` pins the Linux half with `MAILYPOPPINS_DAEMON_SERVICE_OS=linux`, a dry-run install into a sandbox `XDG_CONFIG_HOME` and a fake `systemctl` on `PATH` that records its argv and runs `mp daemon run` in the background on `start` and `restart`.
A second, stateful fake keeps the unit active until two seconds after its daemon exited and ignores a `start` of an active unit, as systemd does, which is what reproduces the PERSO-109 restart.
A live check against systemd and launchd is owner action on the home server and the Mac.

### The macOS half is not smoke-tested here

The plist is generated on Linux through `MAILYPOPPINS_DAEMON_SERVICE_OS=darwin` and compared byte for byte against `tests/fixtures/service/dev.mailypoppins.daemon.plist`, which proves the right bytes and nothing else: `launchctl` and `plutil` are both absent from this host.
The live check - `mp daemon install-service` on macOS, log out and back in, `mp daemon status` reporting a running daemon, then `mp daemon uninstall-service` - is owner action on a Mac, as plan risk 8 anticipated. **Not taken.**
Two questions ride on it: whether `bootstrap` refuses a label it has already loaded (in which case a re-install wants a `bootout` first, which no row pins today), and whether `current_exe()` under a Homebrew `mp` resolves to the version-stamped Cellar path rather than to the `bin/mp` symlink, which would make the agent break at the next `brew upgrade` (`docs/release-process.md`).
