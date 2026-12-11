# Pre-daemon baselines

Frozen record of the CLI and TUI surface as it stood immediately before the native-GUI/daemon
migration (`.agents/workflow/native-gui-daemon/plan.md`, phase 0, ticket #0118). Every later phase
compares against these files rather than against remembered numbers, so nothing in this directory
is regenerated in place: a divergence is a decision, recorded in the phase that causes it.

## Provenance

| Fact | Value |
|---|---|
| Commit | `f8af44b623aba5fdc607fccb21749b7b09ebad95` |
| Tag | `pre-daemon` (same commit; `main` and `daemon` also point here) |
| Captured | 2026-09-09 |
| Binary | `mailypoppins 0.9.0`, `cargo install --path . --locked` |
| Toolchain | `rustc 1.96.0 (ac68faa20 2026-05-25)`, `cargo 1.96.0 (30a34c682 2026-05-25)` |
| Host | Ubuntu 26.04 LTS, Linux 7.0.0-22-generic x86_64 |

`--locked` is not optional. Plain `cargo install --path .` re-resolves the dependency graph past
`Cargo.lock`, and a clap newer than the pinned 4.5.54 renders an empty string default as
`[default: ""]` where 4.5.54 renders `[default: ]` (visible once, in `mp search --help`). The
committed `cli-help.txt` is the lockfile-pinned rendering, which is what `cargo test` sees and what
`tests/snapshots/cli_help_snapshot__cli_help_surface_snapshot.snap` holds.

## Artifacts

### `cli-help.txt`

The whole `mp --help` surface: 50 screens, top level plus every subcommand reached recursively.
Identical to the body of `tests/snapshots/cli_help_snapshot__cli_help_surface_snapshot.snap` (up to
the one trailing blank line insta trims when it stores a snapshot), because `scripts/capture-cli-help.sh` reimplements the walk in `tests/cli_help_snapshot.rs` exactly:
run the real binary, emit a `$ mp … --help` header before each screen, and recurse into every name
listed under `Commands:` in the order clap prints it, skipping clap's auto-generated `help`.

```sh
cargo install --path . --locked
scripts/capture-cli-help.sh > docs/baselines/pre-daemon/cli-help.txt
```

To check the artifact against the snapshot the test suite pins:

```sh
diff <(awk 'f {print} /^---$/ {c++; if (c == 2) f = 1}' \
        tests/snapshots/cli_help_snapshot__cli_help_surface_snapshot.snap) \
     <(head -n -1 docs/baselines/pre-daemon/cli-help.txt)
```

### `tui-keys.json`

`mp dump-keys --json`: 92 bindings across 10 sections, derived from the single `KEYMAP` in
`src/tui/app/keymap.rs`. This is the machine-readable half of the TUI surface; the keys the TUI
hand-dispatches inside overlays are invisible to it and are inventoried separately in
`manual-keys.md` (P0-U2).

```sh
mp dump-keys --json > docs/baselines/pre-daemon/tui-keys.json
diff docs/baselines/pre-daemon/tui-keys.json website/src/data/tui-keys.json
```

The second command is the ANO-1 guard: `website/src/data/tui-keys.json` is generated from the same
`KEYMAP` by `scripts/regen-website-keys.sh`, so a difference means the published key reference has
drifted from the binary. At capture time the two were byte-identical, so the website was not stale.

### `workloads.md` and `measurements.md`

The eight benchmark workloads (W1 to W8) with their exact commands, metrics and acceptance rules,
and the record of which of them this host could take.
They read the deterministic fixture `examples/mkfixture.rs` generates, so the offline ones need no
account and no network.

```sh
cargo run --release --example mkfixture -- --out /tmp/mp-fixture --rows 5000
```

Five measurement rows are `NOT TAKEN` and are owner action; `measurements.md` lists them together
at the end for escalation.

## Instrumentation added for the baseline

### `[TIMING] tui_preview_query`

The preview cost has to be separable from the rest of the paint before the daemon puts a round trip
in the middle of it, so `App::refresh_preview_body` (`src/tui/app/mod.rs`) opens a
`TimingSpan::with_context("tui_preview_query", "<mailbox>/<entry>")` around the store read that
materialises the body: the `open_store` plus the one blob read for a message, or the one draft-file
read for a draft.

```
[TIMING] tui_preview_query [inbox/message #412] start
[TIMING] store_open [<data_dir>/accounts/alice/store.sqlite3] start
[TIMING] store_open [<data_dir>/accounts/alice/store.sqlite3] done: 0 ms
[TIMING] tui_preview_query [inbox/message #412] done: 3 ms
```

The span sits below the memo check, not around the whole refresh, so it counts store reads rather
than frames: a cursor move produces exactly one start/done pair, and the frames that follow while
the cursor stays put produce none. `[TIMING] tui_draw` (one pair per paint, `src/tui/mod.rs`) and
`[TIMING] store_open` (one pair per store handle, `src/store/mod.rs`) bracket it, so subtracting the
preview query from the draw gives the paint cost without the read.

```sh
rg '\[TIMING\] tui_preview_query' <data_dir>/logs/mailypoppins-YYYY-MM-DD.log
```

No run of the real TUI was possible when this landed: the host has no configured account, so the
contract is pinned by a unit test instead
(`the_preview_query_span_is_entered_once_per_body_build` in `src/tui/app/types.rs`), which ingests
two fixture messages, paints, repaints, moves the cursor, and asserts the span was opened once per
body build and not at all on a memo hit. The owner takes the log measurement on a machine with an
account, against the workloads P0-U6 records in `workloads.md`.

## The oracle binary

Phase 4 gates every migrated command on byte parity with the pre-daemon binary, so that binary is a build artifact the test suite needs rather than a memory. `tests/support/parity.rs` resolves it in three steps:

1. `$MP_ORACLE_BIN`, when it names an existing file.
2. `~/.cache/mp-oracle/pre-daemon/mp`, when it is already there.
3. A build of the `pre-daemon` tag into that path.

The cache lives outside the repository because it holds a second checkout and a release target directory, about 1.5 GB, which a `git clean` in the work tree must not throw away.

```sh
mkdir -p ~/.cache/mp-oracle/pre-daemon
git worktree add --detach ~/.cache/mp-oracle/src pre-daemon
cd ~/.cache/mp-oracle/src
CARGO_TARGET_DIR=~/.cache/mp-oracle/target cargo build --release --locked
cp ~/.cache/mp-oracle/target/release/mp ~/.cache/mp-oracle/pre-daemon/mp
```

That is exactly what step 3 runs, each command under `timeout(1)` and the whole sequence under an exclusive `flock` on `~/.cache/mp-oracle/build.lock`, so a parallel suite builds the oracle once and the rest wait for it. When `~/.cache/mp-oracle/src` already exists, the worktree step is replaced by `git archive pre-daemon | tar -x -C ~/.cache/mp-oracle/src`: a worktree can only be registered once, and an export of the tag is just as good a build source since nothing ever commits from it.

`--locked` matters here for the same reason it matters above. The build takes about 75 s on a warm registry (measured on the host in the provenance table) and produces `mailypoppins 0.9.0`, the same version string the working tree carries, which is what lets `mp --version` be one of the parity commands rather than a normalised-away exception.

## Post-cutover divergences

Recorded 2026-09-23.
Every cutover phase has shipped and the freeze did its job, so the CLI surface may now evolve; `cli-help.txt` stays the pre-daemon record and is not regenerated.
`tests/cli_help_snapshot.rs` is the living pin on the help text, and `tests/daemon_read_only_methods.rs` only checks that every `$ mp … --help` screen of this capture is still in the walk.
The sync and send slices (`tests/daemon_sync_slice.rs`, `tests/daemon_send_slice.rs`) check only that each subcommand help still offers the oracle's flags.

- The per-command `--account` fields of `mp contacts search|rebuild|stats`, `mp calendar rebuild`, `mp cutover` and the `mp config` account commands are gone in favour of the global `-A, --account` (`fbd8434`); the pre-daemon binary rejected `mp calendar rebuild -A alpha` with exit 2, which is why the `imip_integration` parity row in `tests/phase5_parity_gate.rs` now spells it `--account alpha`.
- Help lines no longer repeat clap's own default as `(default: N)` prose before `[default: N]` (`36aabb4`).
- `mp list` gained `--json` (`96ce770`).
- The global `-A, --account` help reads `Account to use`, without `(default: first in config)`, which was wrong for `mp calendar rebuild`, `mp contacts rebuild` and `mp cutover` (every account by default).
- The email list gained `Ctrl+d`/`Ctrl+u`, `PgDn`/`PgUp` and `Home`/`End`, so `tui-keys.json` is no longer a byte-identical pin: `tests/phase5_parity_gate.rs` checks that `mp dump-keys --json` still carries every binding of it, and pins the dump byte for byte to `website/src/data/tui-keys.json`.
- The MESSAGE row `Enter / e` split in two (PERSO-92): `Enter` focuses the body pane, as in the desktop client, and `e` alone opens `$EDITOR`. It is the first capture binding to go, so the subset check gained `RETIRED_BINDINGS` in `tests/phase5_parity_gate.rs`, which names each binding the surface gave up on purpose and fails if one comes back or names a binding the capture lacks; `tui-keys.json` stays as captured.
- The EMAIL LIST rows `ce`, `cA` and `cD` dropped their "(Drafts only)" label for "(in Drafts or a conversation)" (PERSO-146), since they also act on a draft member of an expanded conversation; the three captured labels are in `RETIRED_BINDINGS`.
- Four CALENDAR rows changed with the server calendar (PERSO-200): `Enter / e` split into `Enter`, the event card, and `e`, the invitation's `.ics`; `t` goes to today, since the view shows a date range rather than a past / upcoming scope; `V` answers with a comment and a send-response choice; and `r` reads the daemon rather than the disk. The four captured labels are in `RETIRED_BINDINGS`.
- The MESSAGE row `J / K` is spelt `J/K` (PERSO-429), like its neighbour `j/k` on the status line; the captured spelling is in `RETIRED_BINDINGS`.
- The GLOBAL rows `:` and `Ctrl+p` read "Command palette (actions and themes by name)" (PERSO-440), since the TUI palette also switches the colour theme; the two captured labels are in `RETIRED_BINDINGS`.
- `mp outbox list` and `mp list-mailboxes` gained `--json`.
- `mp completions <shell>` is new: it prints a clap_complete script and is on the no-daemon list.
- `mp daemon` and `mp account` are listed in `mp --help` (both carried `hide = true` in the capture); the debug `--daemon` flag stays hidden.
- `mp hooks list|test|replay` is new (#0135): it inspects, dry-runs and replays the mail hooks of `[[accounts.hooks]]` through the `hook.*` methods.
- `-s, --signature` and `--no-signature` are no longer global: only `mp new`, `mp reply`, `mp forward` and `mp send --invite` take them, so the two flag-set tests of the send and sync slices leave them out of the subset check (decided 2026-10-22).
  `-A, --account` stays global and is refused, and hidden, on the commands that act on no account: `mp daemon`, `mp completions`, `mp dump-keys`, `mp account list` and `mp config init|show|add-account|reset-secrets|path`.
- `mp --help` groups its commands under `<Topic> commands:` headings instead of one `Commands:` block (2026-12-11), so the help walkers recurse from either kind of heading.
- The flat commands moved under nouns in 0.14 (PERSO-436): `mp list-messages` is `mp mail list`, `mp mark-approved` is `mp draft approve`, `mp invite accept <selector>` is `mp event respond <selector> accept`, `mp store gc` is `mp util gc`, and so on. The capture keeps the old names; `todays_command` in `tests/support/parity.rs` reads its screen headers under today's, and `oracle_argv` hands the oracle a parity row's argv under its old ones, with `todays_command_names` spelling the command names in the oracle's output as today's.
- A forward's subject opens with Outlook's `FW: ` where the oracle writes `Fwd: ` (decided 2026-10-23), so the forward check of `tests/daemon_draft_slice.rs` expects the prefix by route.

## What is deliberately absent

No interactive TUI numbers: preview latency, cold first paint, mutation propagation and the frame
pacing of a 5000-row refetch all need a terminal and a configured account, and are recorded as
`NOT TAKEN` in `measurements.md` rather than approximated.
The phase 1a spike numbers are committed separately, under `docs/baselines/decisions/`.
