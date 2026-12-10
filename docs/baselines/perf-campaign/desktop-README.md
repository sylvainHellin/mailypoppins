# Desktop frontend performance baseline

`desktop-baseline.json` holds the numbers of the desktop app's frontend (React 19, Vite) before the optimisation campaign.
Each optimisation unit is scored against it with the harness in `clients/desktop/scripts/perf/`.

## Command

```sh
cd clients/desktop
pnpm perf                                  # builds, measures, prints the result path
pnpm perf:compare BEFORE.json AFTER.json   # every metric, before, after, change in percent
```

A result lands in `/var/tmp/mp-perf-desktop/results/<UTC timestamp>_<git short sha>.json`.
When a page's run fails (a gesture or an invalidation that never shows on screen, a page that does not load), the result still holds what was measured and lists the failure, and `pnpm perf` exits 1.
`MP_PERF_SKIP_BUILD=1` reuses the last builds; `MP_PERF_SCALES=1000` measures one scale.
`MP_PERF_RUNS`, `MP_PERF_GESTURE_RUNS`, `MP_PERF_DOWN`, `MP_PERF_UP`, `MP_PERF_BURST`, `MP_PERF_JUMPS` and `MP_PERF_INVALIDATIONS` override the plan of every scale.
A full run takes 10 to 20 minutes on the current code, depending on the host's load; most of it goes to the slow moves at 10 000 and 50 000 rows, and it shortens as moves get faster.

## What is measured

The harness builds the production bundle (`vite build`) for the bundle sizes, and a perf bundle (`vite build --mode perf`) for everything else.
The perf bundle is the browser preview's wiring (the fixture backend under `src/fixture` in place of `@/lib/tauri`), minified, and written outside the project, so neither `dist/` nor `scripts/check-bundle.ts` ever sees it.
Node serves it from a static server on a free port, and drives Playwright's headless Chromium over the Chrome DevTools Protocol at a 1440 by 900 viewport.

Each page load gets a fresh browser context with a generated mailbox injected before the app starts (`scripts/perf/page/fixture-gen.js`).
The generator is seeded, so every run sees the same mailbox: senders, subjects, threads of one to five messages, about 15% unread, 30% with an HTML body.
Dates walk back from 1 December 2026, about 45 minutes apart on average.
The inbox holds 1 000, 10 000 or 50 000 messages, which the list shows as 589, 5 718 and 28 746 conversation rows.

Sampled metrics carry the median (`p50`), the 95th percentile (`p95`, from 5 samples on) and the sample count `n`.
Single values carry `value`.

### Plan per scale

- 1 000 rows: 5 page loads, each with 100 moves down (`j`), 30 up (`k`), a burst of 30 `j` presses, 5 jumps to each end, 3 invalidations.
- 10 000 rows: 5 page loads, each with 10 moves down, 5 up, a burst of 10, 1 jump to each end, 2 invalidations.
- 50 000 rows: 5 page loads with startup and 1 invalidation each; the first load also runs 3 moves down, 2 up and 1 jump to each end, and no burst.

The larger scales run fewer gestures because one move costs about 2 s at 10 000 rows and 11 to 15 s at 50 000 on the current code.
Totals over a sequence carry its length in their name (`selection.down100.*`, `selection.burst10.*`), so a plan change shows up as new metrics in a comparison.

### Bundle

- `bundle.chunk.raw <name>` and `bundle.chunk.gzip <name>`: bytes of each chunk of the production build, with the content hash stripped from the name.
- `bundle.total.*`: all chunks.
- `bundle.before_first_paint.*`: the chunks `index.html` loads before first paint (its scripts, module preloads and stylesheets).

### Startup

Times run from navigation start.

- `startup.fcp`: first contentful paint.
- `startup.first_row_dom` and `startup.first_row_paint`: the first message row in the DOM, and the frame that shows it.
- `startup.interactive`: the later of the first row's frame, the last invoke answered, and the end of the last long task, once 500 ms passed with none of them.
- `startup.fixture_gen`: generating the mailbox (a cost of the harness, inside the startup numbers).
- `startup.fixture_invoke`: time spent inside fixture `invoke` calls.
- `startup.fixture_compute`: time the fixture spent computing the answers that started before `interactive` (the `list_messages` listing above all), without the awaits around them.
- `startup.app_interactive`: the app's own startup, `startup.interactive` less `fixture_gen` and `fixture_compute`, the two costs that exist only on the harness and run on the page's one thread.
- `startup.shell_paint`: the frame that first shows the sidebar, list and reader panes (`[data-pane=sidebar|list|reader]`) together.
- `startup.bootstrap_event`: the fixture's `rebootstrapped` event, the bootstrap answer reaching the app.
- `startup.shell_lead`: `bootstrap_event` less `shell_paint`, positive when the shell was on screen before the bootstrap arrived.
- `startup.date_formatters`: `Intl.DateTimeFormat` constructions and `Date.prototype.toLocale*String` calls before the first message row is in the DOM (each of those calls builds a formatter).
- `startup.longtasks.*`: count and total of tasks over 50 ms.
- `startup.script`, `.layout`, `.style`, `.task`: CPU time from CDP `Performance.getMetrics` (thread ticks).
- `startup.react_commits`, `startup.list_rows`, `load.dom_nodes`, `load.js_heap` (after a forced garbage collection).

`startup.interactive` grows with the mailbox through the generator and the fixture's listing, not through the app; `startup.app_interactive` is the metric that sees an app change.
`date_formatters`, `react_commits`, `list_rows` and `longtasks.count` are counts; the rest are timings.

#### Slow-daemon mode

`MP_PERF_DAEMON_DELAY=<ms>` makes the fixture answer like a slow daemon: the `rebootstrapped` event and every daemon command answer by that delay, while the commands the Tauri side answers itself (`subscribe_events`, `connection_status`, `version_info`, `update_status`, `setting_get`, `setting_set`) stay immediate.
Only the startup is measured, and every startup metric is named `slow<ms>.startup.*`, so it never compares with an immediate-fixture number.
On the immediate fixture the bootstrap arrives one microtask after `subscribe_events`, which hides whether the app paints anything while it waits; `slow<ms>.startup.shell_lead` shows it.

A metric that is in one result only, such as a new metric against `desktop-baseline.json`, is listed after the table under `only before:` or `only after:` and has no change column.

`node scripts/perf/startup-trace.ts <perf dist> [scales] [runs]` breaks startup down for a unit's findings, outside the scoring: per scale it prints the phases from navigation to the first row, each fixture `invoke` with its start, end and answer bytes, the long tasks with the functions that ran in them, and the cost of parsing the whole `list_messages` answer against a 200-row window.
A perf build with `--minify false` gives the functions their names.

### Selection

A move's time runs from the `keydown` event's timestamp.

- `selection.down.cursor_frame` and `selection.up.cursor_frame`: to the frame after the cursor row became the expected row.
- `*.reader_shown`: to the frame after the reader's iframe for that message loaded and turned visible.
- `selection.first_j.*`: the first move after load, kept apart because it loads what the reader needs on first use.
- `selection.downN.*`: long tasks, CPU time and wall time over the whole sequence of moves down.
- `selection.burstN.reader_shown` and `.after_last_key`: presses sent 16 ms apart whatever the page does, until the reader shows the last one, timed from the first and from the last press.
- `jump.G.*` and `jump.gg.*`: to the last and the first row.
- `react.commits_per_move`, `react.renders_per_move`: from React's DevTools hook, which the probe installs before React loads; a render is a function or class component that mounted or did work in the commit.
- `ipc.invokes_per_move`, `ipc.bytes_per_move`: fixture `invoke` calls and the JSON size of their answers, which stands in for the bytes over the IPC; `details["commands@<scale>"].per_move` breaks them down by command.
- `selection.history_growth`: the entries `history.length` gained from the first move down to the last jump, one value per run. It counts the joint session history, which a navigation of the reader's frame grows and a Back walks.
  The expected value is 0, and any value above 0 means a gesture added an entry. How high it reads depends on the scale's plan and on Chromium's cap of 50 on `history.length`: a frame that adds an entry on every move read about 48 at 1 000 messages, 27 at 10 000 and 7 at 50 000.

### Invalidation

- `invalidate.consistent`: one flag change on another client. The harness flips `seen` on the inbox row next to the cursor in the fixture (back again on the next invalidation of the page), emits the `state.invalidate` for the inbox's counts that the daemon would, and stops the clock at the frame after the DOM shows the change: the row's `aria-label` differs from before, and the sidebar's inbox names the fixture's new unread count.
  If the DOM does not show both within the startup budget (30 s, or 4 ms per row above that), the page's run fails, as a gesture that does not reach its frame does.
- `invalidate.react_commits`, `invalidate.react_renders`, `ipc.invokes_per_invalidate`, `ipc.bytes_per_invalidate`, with `details["commands@<scale>"].per_invalidate`: what happened from the event to that frame, a call counted once its answer arrived.
  An app that patches the row from the event without a refetch legitimately reaches zero invokes, but still has to show the change.
- `final.dom_nodes`: after all gestures.

### Calibration

- `calibration`: a fixed workload of the app's kinds (building 3 000 rows, 20 rounds of style recalc and layout over them, sorting and JSON over 200 000 numbers), the median of three passes in a page of its own, before and after each page load.

The workload never changes, so its time measures the CPU share the host gave the run.
`pnpm perf:compare` prints a `calibrated` column next to the raw change for every timing: the change of the timing divided by its run's calibration median at the same scale.
On a shared host the raw timings of an unchanged tree moved by up to 2x between runs, so the calibrated change is the one to score a unit by, and the table sorts by it.

## What the preview cannot measure

- Tauri's IPC: the fixture answers `invoke` in the page, so serialisation across the process boundary, the daemon's work and the socket are absent; the answer bytes are the proxy.
- WebKit: the app runs in WKWebView on macOS, whose style, layout and JavaScript costs differ from Chromium's.
- The `mpmsg` scheme: the fixture serves message bodies from the page, so loading a body over the custom protocol is not in the reader times.
- The Tauri shell itself: window creation, the native menu, notifications.

## Stability

The baseline was run three times on commit `11fb8220`, and `desktop-baseline.json` is the second of the three runs, with one splice.
Commit `fef15cd6` changed what the invalidation measures (a real change the DOM must show, in place of an event that changed nothing), so the `invalidate.*` and `ipc.*_per_invalidate` metrics and `details["commands@<scale>"].per_invalidate` come from the first of two full runs of that commit, and the file's `spliced` field names that run; every other metric is still the run of `11fb8220`.
`scripts/perf/noisy.ts` lists the metrics whose median moved more than 10% between those runs, by metric and scale, with the reason and the spread; each result and `pnpm perf:compare` mark them `noisy`.
The invalidation metrics were decided on the two runs of `fef15cd6`, the rest on the three of `11fb8220`.
A timing counts as noisy when its calibrated value moved more than 10%; any other metric counts as noisy when its raw value did.
65 of the 154 metric and scale pairs are noisy:

- 12 gesture metrics at 50 000 rows, which have 1 to 3 samples because the gestures at that scale run on one page.
- The long-task counts and totals at 1 000 rows: a move there takes 50 to 200 ms, so whether a task crosses the 50 ms threshold depends on the host's load.
- `selection.fixture_invoke_per_move`, a fraction of a millisecond at the browser timer's 0.1 ms resolution.
- `calibration` itself, which measures the load by design.
- 43 other timings, most of the startup and per-move times at 1 000 and 10 000 rows, whose calibrated spread reached 10 to 42% because the host's load changed within a run, between one calibration and the next.

Renders, commits, invokes, answer bytes, list rows and DOM nodes were identical in all three runs of `11fb8220` and, for the invalidation, in both runs of `fef15cd6`, and the JS heap moved by less than 0.1%.
These counts show a 10% change at any scale; a timing marked noisy shows a change only well beyond its spread in `noisy.ts`.
Without the calibration, three earlier runs of the same code at load averages from 40 to 80 had moved 91 of 151 medians by more than 10%, some by a factor of 2.

## Machine

- `sylvain-home-server`: AMD Ryzen 7 PRO 8845HS, 16 threads, 28 GB, Linux, shared with other agent sessions and builds.
- Node 22.23.0, Playwright's chrome-headless-shell 159.0.8154.6, started with `--no-sandbox` because the host has no usable sandbox for it.
- Load average 17 to 38 over the three baseline runs; each run took 10 to 13 minutes.
