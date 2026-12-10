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
A full run of both scales took 2 min 48 s after the build at a load average near 50, and 3 min 23 s to 6 min 51 s at 45 to 95; 5k alone takes about 80 s.
The longest part under load is the first 50k cold start, which waits for the daemon's first store open: that open runs `PRAGMA integrity_check` over the whole store, and the harness waits up to 10 minutes for it.
It writes `/var/tmp/mp-perf/results/<UTC timestamp>_<git short sha>.json` and prints the path.

`compare.sh` prints each metric with its before and after headline, the change in percent and both p95 values, sorted by the size of the change.
A metric that moved by more than 10% is flagged `MOVED`, unless it is noisy.
It also prints how much each phase's calibration moved and warns when one moved by more than 10%: the machine was then under a different load, and the run is worth repeating before a time is trusted.

## Fixtures

`mkfixture --rows N --threaded --rich` makes account `alpha` with the big mailbox `Bulk` (N messages), `inbox` (200 messages and one with a 10 MiB body), `sent` and `archive`, and account `beta` with a small `inbox` and `archive`.
The seed is fixed, so two runs of the generator make the same store.
`--threaded` groups the Bulk rows into threads of several messages, each with a reply in `sent`.
Every 3rd message is read and the others unread, and every 17th carries an attachment.
`--rich` gives every 4th message an HTML body and flags every 13th.
Every 250th Bulk message holds the rare search term.
A threaded reply keeps its raw headers, so the stored HTML is on the thread roots; the harness reads `Bulk/16` as its HTML message.

Bulk opens as conversations in the TUI, so its list has about 1 000 rows at 5k and about 10 000 at 50k (`tui.bulk_rows`).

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
- `rows` (streamed calls): the rows the stream carried.
- `req_bytes`, `resp_bytes`: the bytes of the request and of the whole answer on the socket.

The calls are `state.bootstrap`, `mailbox.list` of account alpha, `message.list` of Bulk with limit 20 and 200, the full `message.list_stream` and `message.list_conversations` of Bulk, `message.get` without a body (`get.nobody`) and with the body of a plain message (`get.plain`), of the HTML message (`get.html`) and of the 10 MiB message (`get.10mib`), `message.html` of the HTML message, and the local `message.search` for a term in most messages (`search.common`) and in a few (`search.rare`).

### Reads under a writer, `writer.*`

A thread of the harness inserts rows into `alpha/Bulk` in a loop through the sync's own `ingest_message`, the way a sync pass writes.
- `writer.message.get.plain.latency` and `writer.message.list.20.latency`: the two reads timed meanwhile, alternating, 50 runs each.
- `writer.insert_rate`: the rows per second that the writer achieved.

This group runs last, so its extra rows touch no other metric.

### CLI, `cli.<command>.*`

The release `mp` runs against the fixture daemon with its output to `/dev/null`, 20 rounds of every command after one warm-up each.
The commands are `mp --version` (`version`), a 20-row and a 5 000-row list of Bulk (`list.20`, `list.5000`), a list over every mailbox of alpha (`list.all_mailboxes`), a local search for the rare term (`search.local`) and a show of an inbox message by its Message-ID (`show`).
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
- `first_full_frame`: the time from start to the first drawn frame that holds the list.
- `open_bulk`: from the key that opens Bulk to its drawn frame.
- `move_down`, `move_up`: from a `j` (200 times) or `k` (50 times) key event to the drawn frame that shows the new preview.
- `move.cpu`: the CPU time of the TUI process and the daemon together per move.
- `draw_only`, `draw_only.cpu`: the wall and thread CPU time of one redraw of the Bulk list, 50 times, with no key between.
- `requests_per_move`, `bytes_per_move`: the daemon requests and bytes per move, from a second pass through the counting proxy.

### Calibration, `machine.calib.<phase>`

A fixed single-thread workload (a random walk over 4 MiB, then JSON encoding and decoding of 2 000 rows), timed on the thread CPU clock and sampled once per round of each phase: `cold_start`, `daemon`, `cli`, `tui` and `writer`.
It shows how loaded the machine was while that phase ran.
`compare.sh` only reports it and warns; dividing the times by it made the spread between baseline runs wider, because the daemon runs on other cores than the calibrating thread.

### Memory

`daemon.peak_rss` is the daemon's peak resident set (`VmHWM`) at the end of the run, in MiB.

## Machine and noise

The baseline ran on `sylvain-home-server`, an AMD Ryzen 7 PRO 8845HS (8 cores, 16 threads, 12 CPUs available to the cgroup) with Linux 7.0.
Other agents shared the machine, and the load average stayed between 45 and 95 during the three baseline runs; `meta.loadavg_before` and `meta.loadavg_after` in each result record it.

`scripts/bench/noisy.txt` lists the metrics whose p50 moved by more than 10% between the three baseline runs of commit `9b932cc5`.
`compare.sh` and the result files mark them `noisy` and never count them as moved.
Under that load every time moved by more than 10%, the CPU times included: run 3 had the lightest load, and its `*.cpu` values were about 0.67 times those of the other two runs, because cores and caches shared with other jobs slow each instruction.
The metrics still scored are the counts: request and response bytes, stream rows, CLI round trips, connections and bytes, TUI requests and bytes per move, and the Bulk row count.
A time is worth reading only when the calibrations of the two runs agree within 10%; `compare.sh` warns otherwise.
Retired-instruction counts would hold under load, but `kernel.perf_event_paranoid` is 4 on this machine, which denies `perf_event_open` to an unprivileged process.

## Baseline

[baseline.json](baseline.json) is the second of the three runs (2026-12-10, 3 min 23 s, load average 82 falling to 47); its times are p50 / p95 in milliseconds.

At 5k:
- `message.list` limit 20: 16 / 32 ms, 9.7 KB; limit 200: 24 / 79 ms, 96 KB.
- `message.list_stream`: 89 / 162 ms, first chunk at 71 ms, 2.4 MB.
- `message.list_conversations`: 160 / 238 ms, 0.99 MB.
- `message.get` with a body: 6 to 8 ms for the small messages, 205 / 312 ms and 10.65 MB for the 10 MiB one.
- `message.search`: common term 153 / 236 ms (50 KB), rare term 15 / 37 ms (10 KB).
- TUI move down 30 / 51 ms, up 22 / 40 ms, 1 request and about 1.2 KB per move; draw alone 11 ms.
- CLI: `mp --version` 25 ms, 20-row list 100 ms, 5 000-row list 673 ms (2.4 MB in 3 round trips), list of every mailbox 146 ms (6 round trips).

At 50k:
- `mailbox.list`: 67 / 83 ms.
- `message.list` limit 20: 11 / 22 ms; limit 200: 14 / 29 ms, 98 KB.
- `message.list_stream`: 286 / 314 ms, first chunk at 164 ms, 24.4 MB.
- `message.list_conversations`: 487 / 551 ms, 10.1 MB.
- `message.get` with a body: about 3 ms for the small messages, 61 / 77 ms for the 10 MiB one.
- `message.search`: common term 481 / 548 ms, rare term 16 / 28 ms (51 KB).
- Cold start: handshake 39 ms, first 20-row list of Bulk 7.7 s, spent waiting for the store open.
- TUI move down 27 / 40 ms, up 29 / 38 ms, 1 request and about 1.2 KB per move; draw alone 26 ms; first full frame 267 ms.
- CLI: 20-row list 65 ms, 5 000-row list 212 ms, list of every mailbox 81 ms.
- Daemon peak resident set: 284 MiB.
