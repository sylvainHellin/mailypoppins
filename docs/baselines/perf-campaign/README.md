# Performance campaign baseline

The harness under `scripts/bench/` measures the daemon, the CLI and the TUI on an isolated daemon and a seeded store.
Each optimisation unit of the campaign is scored against [baseline.json](baseline.json), one run of the harness on the commit before any optimisation.

## Reproduce

```sh
scripts/bench/run.sh                     # both scales; --scales 5k for one
scripts/bench/compare.sh docs/baselines/perf-campaign/baseline.json /var/tmp/mp-perf/results/<new>.json
```

`run.sh` builds the release `mp` on its own, then the `mkfixture` and `perfbench` examples, because a joint build would unify the `test-support` feature into the binary under test.
It makes each fixture once under `/var/tmp/mp-perf/fixtures/<scale>/` and remakes it only when `examples/mkfixture.rs` or its arguments change.
The 5k fixture takes about two minutes, the 50k one over an hour on this machine, because the generator writes one blob file per message.
A run then mirrors the fixture into `/var/tmp/mp-perf/work/<scale>/`, starts `target/release/mp daemon run` on it with `HOME`, `MAILYPOPPINS_CONFIG_DIR` and `MAILYPOPPINS_DATA_DIR` pointing into the mirror, and never touches the live daemon.
The mirror's blob files are hard links to the fixture's, kept from one run to the next (blobs are written by a rename and removed by an unlink, never changed in place); the store and the config are copied afresh each run and whatever the last run added is removed.
A full run of both scales took 2 min 24 s and 2 min 37 s after the build at a load average near 50; 5k alone takes about 35 s.
The first run after a fixture is remade takes about 5 minutes longer, because it hard-links the 66 000 blob files of the 50k fixture into the mirror.
The longest part under load is the first 50k cold start, which waits for the daemon's first store open: that open runs `PRAGMA integrity_check` over the whole store, and the harness waits up to 10 minutes for it.
It writes `/var/tmp/mp-perf/results/<UTC timestamp>_<git short sha>.json` and prints the path.

`compare.sh` prints each metric with its before and after headline, the change in percent and both p95 values, sorted by the size of the change.
A metric that moved by more than 10% is flagged `MOVED`, unless it is noisy.
It also prints how much each phase's calibration moved and warns when one moved by more than 10%: the machine was then under a different load, and the run is worth repeating before a time is trusted.

## Paired A/B runs

```sh
cp target/release/mp /var/tmp/mp-perf/mp-old        # before the change
scripts/bench/run.sh --ab /var/tmp/mp-perf/mp-old target/release/mp --scales 5k
```

A paired run scores one change on a loaded machine, where two separate runs of `run.sh` drift by more than 10%.
It starts the old and the new `mp` as two daemons, each on its own copy of the fixture (`work/<scale>` and `work/<scale>-b`) with its own socket.
Every sample is a pair: the same call on both daemons back to back, the old one first on even turns and the new one first on odd turns.
A burst of load then hits both sides of a pair, and the ratio new/old within a pair cancels most of it.

The cases are the daemon methods of `run` (`latency`, and `ttfc` for the two streams), the six CLI commands (`wall`), 8 readers calling `message.get` and `message.list` at once on 8 connections (`readers8.p50` and `readers8.p95`, the p50 and p95 of each round's 80 calls, 16 rounds), and the two reads under a writer (`writer.*.latency`), with a writer inserting into each side's store.
Each metric has a p50 line and a p95 line in the table, each with the old value, the new value, the ratio and a verdict.
The p50 ratio is the median of the per-pair ratios; the p95 ratio is the new p95 over the old p95.
Each ratio has a bootstrap interval over the pairs (20 000 resamples), stored as `lo` and `hi` in the result file.
With k intervals in a run, each is taken at 1 - 0.05/k, so all of them together hold at 95%, and a binary run against itself shows a difference in about 1 run of 20.
The verdict reads `faster by x%, interval y to z%`, `slower by x%, interval y to z%`, or `no difference shown` when the interval contains 1.
The last lines give how many more file descriptors each daemon held at the end than after its start, and how many intervals showed a difference.
Both daemons ended with 12 or 13 more in the self-checks, so only a gap between old and new points to a leak.
The result goes to `/var/tmp/mp-perf/results/ab_<UTC timestamp>.json`.
A 5k paired run takes about 90 s after the build.

The TUI's times are paired only when the old side has its own TUI driver, because the harness runs the TUI from its own build:

```sh
scripts/bench/build-old.sh 5fbe563b /var/tmp/mp-perf/old   # prints old/mp and old/perfbench
scripts/bench/run.sh --ab /var/tmp/mp-perf/old/mp target/release/mp --old-tui /var/tmp/mp-perf/old/perfbench
```

`build-old.sh` builds `mp` from the old commit, then builds a `perfbench` from the old commit's TUI with this tree's harness, so both drivers take the same steps.
With `--old-tui`, each side runs its TUI driver on its own daemon 6 times, in alternating order.
Sample i of a metric on the old side is paired with sample i of the same metric on the new side, from the pass of the same turn.
The paired metrics are `tui.move_down.*`, `tui.move_up.*` and `tui.burst20.*` (`preview` and `cursor`), `tui.move.cpu`, `tui.draw_only`, `tui.draw_only.cpu`, `tui.first_full_frame` and `tui.open_bulk`.

Two self-checks at 5k on 2026-12-10, with the same binary as old and new, showed no difference in any of the 50 intervals, at a load average between 10 and 23.
A unit test of the interval (`cargo test --release --example perfbench`) checks that a 20% slowdown under load that varies 3 to 1 between pairs is found, and that two draws from the same noise are not told apart.

## Fixtures

`mkfixture --rows N --threaded --rich --needles 10` makes account `alpha` with the big mailbox `Bulk` (N messages), `inbox` (200 messages and one with a 10 MiB body), `sent` and `archive`, and account `beta` with a small `inbox` and `archive`.
The seed is fixed, so two runs of the generator make the same store.
`--threaded` groups the Bulk rows into threads of several messages, each with a reply in `sent`.
Every 3rd message is read and the others unread, and every 17th carries an attachment.
`--rich` gives every 4th message an HTML body and flags every 13th.
`--needles 10` puts the rare search term in 10 Bulk bodies spread evenly over the mailbox, so the rare search returns 10 rows at both scales.
A threaded reply keeps its raw headers, so the stored HTML is on the thread roots; the harness reads `Bulk/16` as its HTML message.

Bulk opens as conversations in the TUI, so its list has about 1 000 rows at 5k and about 10 000 at 50k (`tui.open_bulk.rows`).

## Metrics

Every metric has a `name`, a `scale` (`5k` or `50k`) and a `unit`.
A distribution carries `p50`, `p95` and `n`; a single reading carries `value`.
The headline that `compare.sh` scores is the p50, or the value.
Times are milliseconds and sizes are bytes unless the unit says otherwise.

### Daemon methods, `daemon.<call>.*`

A raw NDJSON client calls each method on one connection after one warm-up call, 50 times, or as many as fit in 4 s for a call slower than 100 ms (at least 10).
The calls go round robin, each method's runs spread evenly over 50 rounds, so a burst of load on the shared machine lands on every method instead of on the one being timed.
- `latency`: the time from writing the request to reading the last line of the answer.
- `cpu`: the daemon's CPU time per call (its process CPU clock read before and after each call).
- `ttfc` (streamed calls): the time to the first chunk.
- `rows`: the rows the answer carried, for the lists, the streams and the searches.
  The harness stops with an error when `message.list` returns other than 20 or 200 rows, the common search other than 100 or the rare search other than 10.
- `req_bytes`, `resp_bytes`: the bytes of the request and of the whole answer on the socket.

The calls are `state.bootstrap`, `mailbox.list` of account alpha, `message.list` of Bulk with limit 20 and 200, the full `message.list_stream` and `message.list_conversations` of Bulk, `message.get` without a body (`get.nobody`) and with the body of a plain message (`get.plain`), of the HTML message (`get.html`) and of the 10 MiB message (`get.10mib`), `message.html` of the HTML message, and the local `message.search` for a term in most messages (`search.common`) and in a few (`search.rare`).

### Reads under a writer, `writer.*`

A thread of the harness inserts rows into `alpha/Bulk` in a loop through the sync's own `ingest_message`, the way a sync pass writes.
- `writer.message.get.plain.latency` and `writer.message.list.20.latency`: the two reads timed meanwhile, alternating, 50 runs each.
- `writer.insert_rate`: the rows per second that the writer achieved.

This group runs last, so its extra rows touch no other metric.

### CLI, `cli.<command>.*`

The release `mp` runs against the fixture daemon with its output to `/dev/null`, 20 rounds of every command after one warm-up each.
The commands are `mp --version` (`version`), a 20-row and a 5 000-row list of Bulk (`list.20`, `list.5000`), a list over every mailbox of alpha (`list.all_mailboxes`), the per-mailbox totals with no rows (`list.count`, `-n 0`), alpha's drafts (`drafts`, `mp list`), the notes (`notes`, `mp notes list`), the calendars (`calendar`, `mp calendar list`), a local search for the rare term (`search.local`) and a show of an inbox message by its Message-ID (`show`).
- `wall`: process start to exit.
- `cpu`: the CPU time of the `mp` process.
- `daemon_cpu`: the daemon's CPU time during the command.
- `round_trips`, `connections`, `bytes`: the requests, socket connections and bytes of one run, counted by a proxy that the harness puts in place of the daemon socket.

### Cold start, `cold_start.*`

The daemon starts six times and the first start is discarded: it reads the store from disk and took 8 s at 5k and 25 s at 50k in the first run, against under 0.5 s and 2 s on a warm page cache.
- `handshake`: process spawn to the first answered request.
- `first_list`: process spawn to the first answered 20-row list of Bulk.

### TUI, `tui.*`

The real TUI (`App`, `ui::view` and its daemon session) runs in a child process of the harness on a 200 by 50 `TestBackend`, driven by key events.
The background work of the TUI's run loop (bootstrap, account opens, mailbox loads) runs inline.
Each key goes through the TUI's own action dispatch, and a step ends at the first drawn frame whose preview pane holds the text of the message under the cursor.
The harness reads that text over a separate daemon session that the counting proxy does not see.
A step that shows no such frame within its budget stops the run with an error, and the driver is killed after 300 s.
- `first_full_frame`: the time from start to the first drawn frame that holds the list.
- `first_full_frame.requests`, `first_full_frame.bytes`: the daemon requests and bytes up to that frame.
- `open_bulk`: from the key that opens Bulk to its drawn frame.
- `open_bulk.requests`, `open_bulk.bytes`, `open_bulk.rows`: the requests, bytes and list rows of that open.
- `move_down.preview`, `move_up.preview`: from a `j` (200 times) or `k` (50 times) key event to the drawn frame that shows the new preview.
- `move_down.cursor`, `move_up.cursor`: from the same key to the first drawn frame with the cursor on its new row.
- `burst20.preview`, `burst20.cursor`: the same two times for 20 `j` keys sent with no frame between them, the way a held key arrives, 10 bursts.
- `burst20.requests`, `burst20.bytes`: the daemon requests and bytes per burst.
- `move.cpu`: the CPU time of the TUI process and the daemon together per move.
- `draw_only`, `draw_only.cpu`: the wall and thread CPU time of one redraw of the Bulk list, 50 times, with no key between.
- `requests_per_move`, `bytes_per_move`: the daemon requests and bytes per move, from a second pass through the counting proxy.
- `rows_built_per_frame`: the most list rows that one frame of the second pass built, an exact count.
  It is bounded by `list_viewport_rows`, the rows the list pane shows, whatever the size of the mailbox.

The TUI loads the preview inside the render pass, so the frame with the moved cursor is also the frame with the new preview, and each `cursor` time equals its `preview` time on the current code.

### Calibration, `machine.calib.<phase>`

A fixed single-thread workload (a random walk over 4 MiB, then JSON encoding and decoding of 2 000 rows), timed on the thread CPU clock and sampled once per round of each phase: `cold_start`, `daemon`, `cli`, `tui` and `writer`.
It shows how loaded the machine was while that phase ran.
`compare.sh` only reports it and warns; dividing the times by it made the spread between baseline runs wider, because the daemon runs on other cores than the calibrating thread.

### Memory

`daemon.peak_rss` is the daemon's peak resident set (`VmHWM`) at the end of the run, in MiB.

## Machine and noise

The baseline ran on `sylvain-home-server`, an AMD Ryzen 7 PRO 8845HS (8 cores, 16 threads, 12 CPUs available to the cgroup) with Linux 7.0.
Other agents shared the machine, and the load average stayed between 26 and 58 during the three baseline runs; `meta.loadavg_before` and `meta.loadavg_after` in each result record it.

`scripts/bench/noisy.txt` lists the metrics whose p50 moved by more than 10% between the three baseline runs of commit `6ab04c6b`.
`compare.sh` and the result files mark them `noisy` and never count them as moved.
The phase calibrations of those runs moved by up to 77% from one run to the next, and only 6 of the 130 times held within 10% across all three, CPU times included.
Under that load the metrics still scored are the counts: request and response bytes, stream and list rows, CLI round trips, connections and bytes, TUI requests and bytes per move, and the Bulk row count.
None of them moved between the three runs.
A time between two builds is compared with a paired run (`run.sh --ab`), which puts both builds under the same load.
A time from two separate runs of `run.sh` is worth reading only when the calibrations of the two runs agree within 10%; `compare.sh` warns otherwise.
Retired-instruction counts would hold under load, but `kernel.perf_event_paranoid` is 4 on this machine, which denies `perf_event_open` to an unprivileged process.

## Baseline

[baseline.json](baseline.json) is the first of the three runs (2026-12-10, load average 26 rising to 43), whose time p50 is the middle one of the three runs more often than either other run's.
Its times are p50 / p95 in milliseconds.
It predates the CLI rows `list.count`, `drafts`, `notes` and `calendar`, which `compare.sh` lists as only in the newer file.

At 5k:
- `message.list` limit 20: 4.6 / 7.5 ms, 9.7 KB; limit 200: 7.4 / 11.6 ms, 96 KB.
- `message.list_stream`: 24 / 39 ms, first chunk at 20 ms, 2.4 MB.
- `message.list_conversations`: 38 / 55 ms, 0.99 MB.
- `message.get` with a body: about 2.3 ms for the small messages, 43 / 61 ms and 10.65 MB for the 10 MiB one.
- `message.search`: common term 33 / 45 ms (100 rows, 50 KB), rare term 3.7 / 6.1 ms (10 rows, 5.1 KB).
- TUI: move down to the new preview 10.6 / 21.5 ms, up 5.7 / 9.8 ms, a burst of 20 moves 9.7 / 18.2 ms per move, 1 request and about 1.2 KB per move; draw alone 2.6 ms.
- TUI: first full frame 381 ms after 9 requests and 10.8 MB; opening Bulk 154 ms, 2 requests, 0.99 MB, 1 000 rows.
- CLI: `mp --version` 7.4 ms, 20-row list 26 ms, 5 000-row list 155 ms (2.4 MB in 3 round trips), list of every mailbox 40 ms (6 round trips).
- Cold start: handshake 10 ms, first 20-row list of Bulk 340 ms.

At 50k:
- `mailbox.list`: 54 / 74 ms.
- `message.list` limit 20: 8.0 / 12.7 ms; limit 200: 11.3 / 16.3 ms, 98 KB.
- `message.list_stream`: 210 / 239 ms, first chunk at 145 ms, 24.4 MB.
- `message.list_conversations`: 373 / 471 ms, 10.1 MB.
- `message.get` with a body: about 2.4 ms for the small messages, 48 / 62 ms for the 10 MiB one.
- `message.search`: common term 312 / 372 ms (100 rows, 51 KB), rare term 9.3 / 14.3 ms (10 rows, 5.2 KB).
- TUI: move down to the new preview 40.6 / 56.9 ms, up 29.8 / 49.7 ms, a burst of 20 moves 29.9 / 36.6 ms per move, 1 request and about 1.2 KB per move; draw alone 31 ms.
- TUI: first full frame 455 ms after 9 requests and 10.8 MB; opening Bulk 511 ms, 2 requests, 10.1 MB, 10 000 rows.
- CLI: 20-row list 70 ms, 5 000-row list 223 ms, list of every mailbox 91 ms.
- Cold start: handshake 32 ms, first 20-row list of Bulk 5.4 s, spent waiting for the store open.
- Reads under a writer: `message.get` 4.0 / 15.2 ms and `message.list` limit 20 12.0 / 29.4 ms, with the writer at 9.3 rows/s against 88 rows/s at 5k.
- Daemon peak resident set: 273 MiB.
