// `pnpm perf`: the desktop frontend's performance harness. Builds the
// production bundle (its sizes) and the perf bundle (the browser preview's
// fixture wiring, minified, outside the project), serves the latter on a free
// port, drives Playwright's headless Chromium over CDP through a generated
// mailbox at each scale, and writes one JSON result file.
//
// Environment: MP_PERF_SCALES (default 1000,10000,50000), MP_PERF_SKIP_BUILD=1
// (reuse the last builds), MP_PERF_SCRATCH (default /var/tmp/mp-perf-desktop),
// MP_PERF_CHROME, and MP_PERF_RUNS, _GESTURE_RUNS, _DOWN, _UP, _BURST, _JUMPS,
// _INVALIDATIONS to override every scale's plan (see PLANS).
// MP_PERF_DAEMON_DELAY=<ms> runs the slow-daemon mode: the fixture holds the
// bootstrap event and every daemon answer back by that delay, only the
// startup is measured, and each startup metric is named `slow<ms>.startup.*`
// so it never compares with the immediate fixture's.
// MP_PERF_LIST_PATCH=0 runs a daemon without the `list.patch` capability: the
// invalidation gesture then sends only the `state.invalidate`, and the app
// reads the list again, as before the capability. By default the fixture
// offers it and the gesture also sends the row's `list.patch`, as the daemon
// does; the metrics keep their names either way.
// MP_PERF_CONV_PATCH=0 runs a daemon without the `conversation.patch`
// capability: the default conversation view then reads the list again on
// every change, as before the capability. By default the fixture offers it
// and each change also sends the touched conversation's `conversation.patch`.
// The invalidation gestures cycle through the kinds of change (INVALIDATION_KINDS):
// MP_PERF_INVALIDATIONS=5 measures each once per page.
// MP_PERF_FLAT=1 shows the inbox as a flat list instead of conversations
// (the prefs' `flatListAccounts`): a daemon patches flat rows only, so only
// this mode measures what a patch spares; its figures compare with a flat
// run's, never with the default conversation run's.

import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, openSync, readdirSync, readFileSync, writeFileSync, closeSync } from "node:fs";
import { cpus, hostname, loadavg, totalmem } from "node:os";
import { join } from "node:path";
import { bundleMetrics } from "./bundle-size.ts";
import { launch, Page, type Cdp } from "./cdp.ts";
import { noisyReason } from "./noisy.ts";
import { serve } from "./serve.ts";
import { sampled, single, type Metric, type Result } from "./stats.ts";

const HERE = import.meta.dirname;
const DESKTOP = join(HERE, "..", "..");
const SCRATCH = process.env.MP_PERF_SCRATCH ?? "/var/tmp/mp-perf-desktop";
const SCALES = (process.env.MP_PERF_SCALES ?? "1000,10000,50000").split(",").map(Number);
const SEED = 20261209;
const WIDTH = 1440;
const HEIGHT = 900;
const BURST_GAP_MS = 16;
const DAEMON_DELAY = Number(process.env.MP_PERF_DAEMON_DELAY ?? 0);
/** The startup metrics' prefix: none on the immediate fixture, `slow<ms>.` on a slow daemon. */
const STARTUP = DAEMON_DELAY > 0 ? `slow${DAEMON_DELAY}.startup` : "startup";
/** Whether the fixture daemon patches every listing change (`list.patch`). */
const LIST_PATCH = process.env.MP_PERF_LIST_PATCH !== "0";
/** Whether the fixture daemon patches every conversation listing change (`conversation.patch`). */
const CONV_PATCH = process.env.MP_PERF_CONV_PATCH !== "0";
/** The changes the invalidation gestures make, in turn: `in` moves back what `out` moved. */
const INVALIDATION_KINDS = ["read", "star", "out", "in", "new"] as const;
/** Whether the inbox shows as a flat list rather than conversations. */
const FLAT = process.env.MP_PERF_FLAT === "1";

/**
 * What one scale measures. Every scale loads `runs` fresh pages; the key
 * gestures run on the first `gestureRuns` of them. The full protocol (100
 * moves down, 30 up, a burst of 30, 5 jumps each way) runs at 1 000 rows;
 * the larger scales run fewer gestures, since one move costs about 2.5 s at
 * 10 000 rows and 12 s at 50 000 on the current code, which would turn a
 * run of minutes into hours. A metric's `n` says how many samples it holds.
 */
type Plan = { runs: number; gestureRuns: number; down: number; up: number; burst: number; jumps: number; invalidations: number };
const PLANS: Record<number, Plan> = {
  1000: { runs: 5, gestureRuns: 5, down: 100, up: 30, burst: 30, jumps: 5, invalidations: 3 },
  10000: { runs: 5, gestureRuns: 5, down: 10, up: 5, burst: 10, jumps: 1, invalidations: 2 },
  50000: { runs: 5, gestureRuns: 1, down: 3, up: 2, burst: 0, jumps: 1, invalidations: 1 },
};
const DEFAULT_PLAN: Plan = { runs: 5, gestureRuns: 1, down: 3, up: 2, burst: 0, jumps: 1, invalidations: 1 };

/** The scale's plan, with any MP_PERF_<FIELD> override from the environment. */
function planFor(scale: number): Plan {
  const p = { ...(PLANS[scale] ?? DEFAULT_PLAN) };
  for (const k of Object.keys(p) as (keyof Plan)[]) {
    const v = process.env[`MP_PERF_${k.replace(/[A-Z]/g, (c) => `_${c}`).toUpperCase()}`];
    if (v !== undefined) p[k] = Number(v);
  }
  p.gestureRuns = Math.min(p.gestureRuns, p.runs);
  return p;
}

/** How long a page may take to settle after its navigation, by scale. */
const startupBudget = (scale: number) => Math.max(30_000, scale * 4);
/** How long one key press may take to reach its frame and its reader. */
const moveBudget = (scale: number) => Math.max(10_000, scale);

const PROBE = readFileSync(join(HERE, "page", "probe.js"), "utf8");
const GEN = readFileSync(join(HERE, "page", "fixture-gen.js"), "utf8");

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const log = (s: string) => process.stderr.write(`[perf] ${s}\n`);

function withTimeout<T>(p: Promise<T>, ms: number, what: string): Promise<T> {
  let timer: NodeJS.Timeout;
  return Promise.race([
    p.finally(() => clearTimeout(timer)),
    new Promise<T>((_, reject) => (timer = setTimeout(() => reject(new Error(`${what}: no answer after ${ms} ms`)), ms))),
  ]);
}

function build(name: string, args: string[], env: Record<string, string> = {}): void {
  const logPath = join(SCRATCH, `build-${name}.log`);
  const fd = openSync(logPath, "w");
  const t0 = Date.now();
  const r = spawnSync("pnpm", ["exec", "vite", "build", ...args], { cwd: DESKTOP, env: { ...process.env, ...env }, stdio: ["ignore", fd, fd] });
  closeSync(fd);
  if (r.status !== 0) throw new Error(`the ${name} build failed (exit ${r.status}); see ${logPath}`);
  log(`${name} build in ${((Date.now() - t0) / 1000).toFixed(1)} s`);
}

/** Resident memory of a process and its descendants, in MB, from /proc. */
function treeRssMb(root: number): number {
  const kids = new Map<number, number[]>();
  const rss = new Map<number, number>();
  for (const d of readdirSync("/proc")) {
    if (!/^\d+$/.test(d)) continue;
    try {
      const stat = readFileSync(`/proc/${d}/stat`, "utf8");
      const f = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
      const pid = Number(d);
      const ppid = Number(f[1]);
      rss.set(pid, Number(f[21]) * 4096);
      kids.set(ppid, [...(kids.get(ppid) ?? []), pid]);
    } catch {
      // gone meanwhile
    }
  }
  let total = 0;
  const stack = [root];
  while (stack.length) {
    const p = stack.pop()!;
    total += rss.get(p) ?? 0;
    stack.push(...(kids.get(p) ?? []));
  }
  return Math.round(total / 1e6);
}

/** Samples by metric, for one scale. */
class Acc {
  readonly samples = new Map<string, { unit: string; values: number[] }>();
  add(name: string, unit: string, v: number | null | undefined): void {
    if (v === null || v === undefined || !Number.isFinite(v)) return;
    const e = this.samples.get(name) ?? { unit, values: [] };
    e.values.push(v);
    this.samples.set(name, e);
  }
  metrics(scale: number): Metric[] {
    return [...this.samples].map(([name, { unit, values }]) => sampled(name, scale, unit, values));
  }
}

type Wait = {
  timedOut: boolean;
  keyFirst: number | null;
  keyLast: number | null;
  keys: number;
  cursorFrame: number | null;
  readerShown: number | null;
  target: string;
  seen: string | null;
  from: string | null;
};
type Counted = { commits: number; renders: number; calls: [string, number][]; fixtureMs: number };
/** `__perf.invalidate`: counts up to the frame that showed the change, or why none did. */
type Invalidated =
  | { timedOut: false; ms: number; domMs: number; commits: number; renders: number; started: number; calls: [string, number][]; eventBytes: number }
  | { timedOut: true; started: number; commits: number; detail: string };
type PerfMetrics = Record<string, number>;

async function perfMetrics(page: Page): Promise<PerfMetrics> {
  const r = await page.send<{ metrics: { name: string; value: number }[] }>("Performance.getMetrics");
  return Object.fromEntries(r.metrics.map((m) => [m.name, m.value]));
}

/** Invoke commands and their answer bytes over the gestures of one kind. */
type Tally = { gestures: number; cmds: Record<string, { calls: number; bytes: number }> };
type Tallies = Record<"move" | "invalidate", Tally>;
const newTallies = (): Tallies => ({ move: { gestures: 0, cmds: {} }, invalidate: { gestures: 0, cmds: {} } });

/** Adds one gesture's invokes to `into`. */
function tally(into: Tally, calls: [string, number][]): void {
  into.gestures++;
  for (const [cmd, bytes] of calls) {
    const t = (into.cmds[cmd] ??= { calls: 0, bytes: 0 });
    t.calls++;
    t.bytes += Math.max(0, bytes);
  }
}

/**
 * One key gesture: arm the watch, press, wait for the frame (and the
 * reader), let the move's trailing work settle, and return what it counted.
 */
async function gesture(page: Page, arm: Record<string, unknown>, press: () => Promise<void>, budget: number): Promise<{ w: Wait; c: Counted }> {
  await page.eval(`(__perf.count(true), __perf.arm(${JSON.stringify(arm)}))`);
  await press();
  const r = await withTimeout(
    page.eval<{ w: Wait; c: Counted }>(`(async () => { const w = await __perf.wait(${budget}); await __perf.settle(); return { w, c: __perf.count(false) }; })()`),
    budget + 30_000,
    "a key gesture",
  );
  if (r.w.timedOut) {
    throw new Error(`the gesture ${JSON.stringify(arm)} did not settle in ${budget} ms: cursor on ${r.w.seen}, wanted ${r.w.target}, ${r.w.keys} key(s) seen`);
  }
  return r;
}

const ms = (a: number | null, b: number | null) => (a === null || b === null ? null : b - a);

/**
 * A fixed workload of the same kinds as the app's (building rows, style
 * recalc and layout over them, sorting and JSON), in milliseconds. On a
 * shared host the CPU share a run gets moves every time by up to 2x, so
 * `perf:compare` rescales the timings of two results by the ratio of their
 * calibration medians; the workload never changes, so neither does its
 * expected time.
 */
const CALIBRATION = `(() => {
  const style = document.createElement("style");
  style.textContent = ".c0 .r { padding: 1px 4px; } .c1 .r { padding: 2px 3px; } .r b { font-weight: 600; }";
  document.head.appendChild(style);
  const root = document.createElement("div");
  document.body.appendChild(root);
  const t0 = performance.now();
  let h = 0;
  for (let i = 0; i < 3000; i++) {
    const r = document.createElement("div");
    r.className = "r";
    r.innerHTML = "<span>Sender " + i + "</span><b>Subject " + ((i * 7) % 113) + "</b><i>" + i + "</i>";
    root.appendChild(r);
  }
  for (let k = 0; k < 20; k++) {
    root.className = "c" + (k % 2);
    root.style.width = 600 + k + "px";
    h += root.offsetHeight;
  }
  const a = [];
  for (let i = 0; i < 200000; i++) a.push((i * 2654435761) % 1000003);
  a.sort((x, y) => x - y);
  h += JSON.parse(JSON.stringify(a.slice(0, 50000))).length;
  const t = performance.now() - t0;
  root.remove();
  style.remove();
  return h > 0 ? t : -1;
})()`;

/** The median of three calibration passes, in a page of its own so the app page's counters stay clean. */
async function calibrate(cdp: Cdp): Promise<number> {
  const page = await Page.open(cdp, WIDTH, HEIGHT);
  try {
    const t: number[] = [];
    for (let i = 0; i < 3; i++) t.push(await page.eval<number>(CALIBRATION));
    return t.sort((x, y) => x - y)[1];
  } finally {
    await page.close();
  }
}

type Ctx = { cdp: Cdp; url: string; browserPid: number; details: Record<string, unknown>; failures: Result["failures"] };

async function oneRun(
  ctx: Ctx,
  scale: number,
  plan: Plan,
  gestures: boolean,
  acc: Acc,
  commands: Tallies,
): Promise<void> {
  acc.add("calibration", "ms", await calibrate(ctx.cdp));
  const page = await Page.open(ctx.cdp, WIDTH, HEIGHT);
  let crashed: Error | null = null;
  const offCrash = ctx.cdp.on("Inspector.targetCrashed", (_p, sid) => {
    if (sid === page.sessionId) crashed = new Error("the renderer crashed");
  });
  try {
    await page.send("Performance.enable", { timeDomain: "threadTicks" });
    await page.send("Page.addScriptToEvaluateOnNewDocument", { source: `window.__mpPerf = ${JSON.stringify({ scale, seed: SEED, daemonDelay: DAEMON_DELAY, listPatch: LIST_PATCH, convPatch: CONV_PATCH, flat: FLAT })};\n${PROBE}\n${GEN}` });
    const loaded = new Promise<void>((resolve) => {
      const off = ctx.cdp.on("Page.loadEventFired", (_p, sid) => {
        if (sid === page.sessionId) {
          off();
          resolve();
        }
      });
    });
    const t0 = Date.now();
    await page.send("Page.navigate", { url: ctx.url });
    const budget = startupBudget(scale);
    await withTimeout(loaded, budget, "the load event");
    type Startup = {
      fixtureStart: number | null;
      fixtureReady: number | null;
      fcp: number | null;
      firstRowDom: number | null;
      firstRowPaint: number | null;
      interactive: number;
      longtasks: { count: number; total: number; blocking: number } | null;
      commits: number;
      fixtureInvokeMs: number;
      fixtureComputeMs: number;
      bootstrapAt: number | null;
      shellPaint: number | null;
      formatters: number | null;
      rows: number | null;
    };
    let s: Startup;
    try {
      s = await withTimeout(page.eval<Startup>(`__perf.waitStartup(500, ${budget})`), budget + 10_000, "startup");
    } catch (e) {
      const rss = treeRssMb(ctx.browserPid);
      throw new Error(`${crashed ?? (e as Error).message}; after ${((Date.now() - t0) / 1000).toFixed(1)} s, browser RSS ${rss} MB`);
    }
    if (s.rows !== null && s.rows < 1) throw new Error("the inbox listed no rows");
    log(`  scale ${scale}: interactive at ${Math.round(s.interactive)} ms, ${s.rows} list rows`);
    acc.add(`${STARTUP}.fixture_gen`, "ms", ms(s.fixtureStart, s.fixtureReady));
    acc.add(`${STARTUP}.fcp`, "ms", s.fcp);
    acc.add(`${STARTUP}.first_row_dom`, "ms", s.firstRowDom);
    acc.add(`${STARTUP}.first_row_paint`, "ms", s.firstRowPaint);
    acc.add(`${STARTUP}.interactive`, "ms", s.interactive);
    acc.add(`${STARTUP}.fixture_invoke`, "ms", s.fixtureInvokeMs);
    // The app's own startup: interactive less the two costs that exist only on
    // the harness, the generator and the fixture computing its answers (the
    // inbox listing above all), both synchronous on the page's one thread.
    acc.add(`${STARTUP}.fixture_compute`, "ms", s.fixtureComputeMs);
    acc.add(`${STARTUP}.app_interactive`, "ms", s.interactive - (ms(s.fixtureStart, s.fixtureReady) ?? 0) - s.fixtureComputeMs);
    acc.add(`${STARTUP}.shell_paint`, "ms", s.shellPaint);
    acc.add(`${STARTUP}.bootstrap_event`, "ms", s.bootstrapAt);
    // Positive: the shell was on screen that long before the bootstrap reached the app.
    acc.add(`${STARTUP}.shell_lead`, "ms", ms(s.shellPaint, s.bootstrapAt));
    acc.add(`${STARTUP}.date_formatters`, "count", s.formatters);
    acc.add(`${STARTUP}.react_commits`, "count", s.commits);
    acc.add(`${STARTUP}.list_rows`, "count", s.rows);
    if (s.longtasks) {
      acc.add(`${STARTUP}.longtasks.count`, "count", s.longtasks.count);
      acc.add(`${STARTUP}.longtasks.total`, "ms", s.longtasks.total);
    }
    const pm0 = await perfMetrics(page);
    acc.add(`${STARTUP}.script`, "ms", pm0.ScriptDuration * 1000);
    acc.add(`${STARTUP}.layout`, "ms", pm0.LayoutDuration * 1000);
    acc.add(`${STARTUP}.style`, "ms", pm0.RecalcStyleDuration * 1000);
    acc.add(`${STARTUP}.task`, "ms", pm0.TaskDuration * 1000);
    if (DAEMON_DELAY > 0) return;
    acc.add("load.dom_nodes", "count", await page.eval<number>("__perf.domNodes()"));
    await page.eval("gc()");
    const heap = await page.send<{ usedSize: number }>("Runtime.getHeapUsage");
    acc.add("load.js_heap", "MB", heap.usedSize / 1e6);

    const budgetMove = moveBudget(scale);
    // The first move loads what the reader needs on first use: measured on its own.
    const first = await gesture(page, { steps: 1, reader: true }, () => page.press("j"), budgetMove);
    acc.add("selection.first_j.cursor_frame", "ms", ms(first.w.keyFirst, first.w.cursorFrame));
    acc.add("selection.first_j.reader_shown", "ms", ms(first.w.keyFirst, first.w.readerShown));
    if (gestures) await selectionGestures(page, scale, plan, acc, commands);

    for (let i = 0; i < plan.invalidations; i++) {
      await page.eval("__perf.count(true)");
      const kind = INVALIDATION_KINDS[i % INVALIDATION_KINDS.length];
      const inv = await withTimeout(page.eval<Invalidated>(`__perf.invalidate(${budget}, ${JSON.stringify(kind)})`), budget + 10_000, "the invalidation");
      await page.eval("__perf.count(false)");
      if (inv.timedOut) {
        throw new Error(`the DOM did not show a ${kind} change in ${budget} ms (${inv.started} invoke(s) started, ${inv.commits} commit(s)): ${inv.detail}`);
      }
      acc.add("invalidate.consistent", "ms", inv.ms);
      acc.add("invalidate.react_commits", "count", inv.commits);
      acc.add("invalidate.react_renders", "count", inv.renders);
      acc.add("ipc.invokes_per_invalidate", "count", inv.calls.length);
      const bytes = inv.calls.reduce((t, [, b]) => t + Math.max(0, b), 0);
      acc.add("ipc.bytes_per_invalidate", "B", bytes);
      acc.add("event.bytes_per_invalidate", "B", inv.eventBytes);
      acc.add(`invalidate.${kind}.consistent`, "ms", inv.ms);
      acc.add(`ipc.invokes_per_${kind}`, "count", inv.calls.length);
      acc.add(`ipc.list_reads_per_${kind}`, "count", inv.calls.filter(([cmd]) => cmd === "list_messages").length);
      acc.add(`ipc.bytes_per_${kind}`, "B", bytes);
      acc.add(`event.bytes_per_${kind}`, "B", inv.eventBytes);
      tally(commands.invalidate, inv.calls);
      await page.eval("__perf.settle()");
    }
    acc.add("final.dom_nodes", "count", await page.eval<number>("__perf.domNodes()"));
    // Again at the end, as the host's load may have changed over the page's gestures.
    acc.add("calibration", "ms", await calibrate(ctx.cdp));
  } finally {
    offCrash();
    await page.close();
  }
}

/** The key gestures of one run: moves down and up, a burst, jumps to the ends. */
async function selectionGestures(
  page: Page,
  scale: number,
  plan: Plan,
  acc: Acc,
  commands: Tallies,
): Promise<void> {
  const { down: DOWN, up: UP, burst: BURST, jumps: JUMPS } = plan;
  const budgetMove = moveBudget(scale);
  const historyBefore = await page.eval<number>("__perf.historyLength()");
  {
    const a = await page.eval<number>("performance.now()");
    const pmA = await perfMetrics(page);
    for (let i = 0; i < DOWN; i++) {
      const { w, c } = await gesture(page, { steps: 1, reader: true }, () => page.press("j"), budgetMove);
      acc.add("selection.down.cursor_frame", "ms", ms(w.keyFirst, w.cursorFrame));
      acc.add("selection.down.reader_shown", "ms", ms(w.keyFirst, w.readerShown));
      acc.add("react.commits_per_move", "count", c.commits);
      acc.add("react.renders_per_move", "count", c.renders);
      acc.add("ipc.invokes_per_move", "count", c.calls.length);
      acc.add("ipc.bytes_per_move", "B", c.calls.reduce((t, [, b]) => t + Math.max(0, b), 0));
      acc.add("selection.fixture_invoke_per_move", "ms", c.fixtureMs);
      tally(commands.move, c.calls);
    }
    const b = await page.eval<number>("performance.now()");
    const pmB = await perfMetrics(page);
    log(`  scale ${scale}: ${DOWN} moves down in ${Math.round(b - a)} ms`);
    const lt = await page.eval<{ count: number; total: number } | null>(`__perf.longtasks === null ? null : __perf.longtasksBetween(${a}, ${b})`);
    // The sequence's totals carry its length in their name: a plan change
    // makes them new metrics instead of a silent change of meaning.
    const seq = `selection.down${DOWN}`;
    if (lt) {
      acc.add(`${seq}.longtasks.count`, "count", lt.count);
      acc.add(`${seq}.longtasks.total`, "ms", lt.total);
    }
    acc.add(`${seq}.script`, "ms", (pmB.ScriptDuration - pmA.ScriptDuration) * 1000);
    acc.add(`${seq}.layout`, "ms", (pmB.LayoutDuration - pmA.LayoutDuration) * 1000);
    acc.add(`${seq}.style`, "ms", (pmB.RecalcStyleDuration - pmA.RecalcStyleDuration) * 1000);
    acc.add(`${seq}.wall`, "ms", b - a);
  }

  for (let i = 0; i < UP; i++) {
    const { w } = await gesture(page, { steps: -1, reader: true }, () => page.press("k"), budgetMove);
    acc.add("selection.up.cursor_frame", "ms", ms(w.keyFirst, w.cursorFrame));
    acc.add("selection.up.reader_shown", "ms", ms(w.keyFirst, w.readerShown));
  }

  if (BURST > 0) {
    // A burst: the presses leave 16 ms apart whatever the page is doing.
    const burst = await gesture(
      page,
      { steps: BURST, reader: true },
      async () => {
        const sent: Promise<void>[] = [];
        for (let i = 0; i < BURST; i++) {
          sent.push(page.press("j"));
          if (i < BURST - 1) await sleep(BURST_GAP_MS);
        }
        await Promise.all(sent);
      },
      budgetMove * 3,
    );
    acc.add(`selection.burst${BURST}.reader_shown`, "ms", ms(burst.w.keyFirst, burst.w.readerShown));
    acc.add(`selection.burst${BURST}.after_last_key`, "ms", ms(burst.w.keyLast, burst.w.readerShown));
  }

  {
    for (let i = 0; i < JUMPS; i++) {
      const g = await gesture(page, { to: "last", reader: true }, () => page.press("G", { shift: true }), budgetMove);
      acc.add("jump.G.cursor_frame", "ms", ms(g.w.keyFirst, g.w.cursorFrame));
      acc.add("jump.G.reader_shown", "ms", ms(g.w.keyFirst, g.w.readerShown));
      const gg = await gesture(
        page,
        { to: "first", reader: true },
        async () => {
          await page.press("g");
          await page.press("g");
        },
        budgetMove,
      );
      acc.add("jump.gg.cursor_frame", "ms", ms(gg.w.keyLast, gg.w.cursorFrame));
      acc.add("jump.gg.reader_shown", "ms", ms(gg.w.keyLast, gg.w.readerShown));
    }
  }
  // The session history entries all the gestures added.
  acc.add("selection.history_growth", "count", (await page.eval<number>("__perf.historyLength()")) - historyBefore);
}

/** Per invoke command, the calls and answer bytes of one gesture, averaged over the gestures counted. */
function perGesture({ gestures, cmds }: Tally) {
  if (gestures === 0) return null;
  return Object.fromEntries(
    Object.entries(cmds)
      .sort((a, b) => b[1].bytes - a[1].bytes)
      .map(([cmd, { calls, bytes }]) => [cmd, { calls: calls / gestures, bytes: Math.round(bytes / gestures) }]),
  );
}

async function main(): Promise<void> {
  const started = new Date();
  const t0 = Date.now();
  for (const d of ["", "results"]) mkdirSync(join(SCRATCH, d), { recursive: true });
  const prod = join(SCRATCH, "dist-prod");
  const perfOut = join(SCRATCH, "dist-perf");
  if (process.env.MP_PERF_SKIP_BUILD !== "1") {
    build("production", ["--outDir", prod, "--emptyOutDir"]);
    build("perf", ["--mode", "perf"], { MP_PERF_OUT: perfOut });
  }
  const git = (...a: string[]) => execFileSync("git", a, { cwd: DESKTOP, encoding: "utf8" }).trim();
  const sha = git("rev-parse", "--short", "HEAD");
  const dirty = git("status", "--porcelain", "--", ".").length > 0;

  const metrics: Metric[] = [];
  const failures: Result["failures"] = [];
  const details: Record<string, unknown> = {};
  const plans: Record<number, Plan> = {};
  const bundle = bundleMetrics(prod);
  metrics.push(...bundle.metrics);

  const server = await serve(perfOut);
  const browser = await launch(SCRATCH);
  // An interrupted run takes its browser along instead of leaving it to run on.
  for (const sig of ["SIGINT", "SIGTERM"] as const) {
    process.once(sig, () => {
      browser.proc.kill("SIGKILL");
      process.exit(130);
    });
  }
  log(`${browser.version}, preview at ${server.url}`);
  try {
    for (const scale of SCALES) {
      const plan = planFor(scale);
      plans[scale] = plan;
      const acc = new Acc();
      const commands = newTallies();
      let ok = 0;
      for (let run = 0; run < plan.runs; run++) {
        const tr = Date.now();
        try {
          const ctx = { cdp: browser.cdp, url: server.url, browserPid: browser.proc.pid!, details, failures };
          await oneRun(ctx, scale, plan, run < plan.gestureRuns, acc, commands);
          ok++;
          log(`scale ${scale} run ${run + 1}/${plan.runs} in ${((Date.now() - tr) / 1000).toFixed(1)} s`);
        } catch (e) {
          const reason = (e as Error).message;
          log(`scale ${scale} run ${run + 1}: ${reason}`);
          failures.push({ group: "run", scale, reason: `run ${run + 1}: ${reason}` });
          // A scale that does not load will not load on the next page either.
          if (ok === 0) break;
        }
      }
      metrics.push(...acc.metrics(scale), single("runs.completed", scale, "count", ok));
      details[`commands@${scale}`] = {
        per_move: perGesture(commands.move),
        per_invalidate: perGesture(commands.invalidate),
      };
    }
  } finally {
    await browser.stop();
    await server.close();
  }

  for (const m of metrics) {
    const why = noisyReason(m);
    if (why) m.noisy = why;
  }
  details.bundle_chunks = bundle.chunks;
  details.config = { scales: SCALES, seed: SEED, daemon_delay_ms: DAEMON_DELAY, list_patch: LIST_PATCH, conv_patch: CONV_PATCH, flat: FLAT, viewport: [WIDTH, HEIGHT], burst_gap_ms: BURST_GAP_MS, plans };
  details.duration_s = Math.round((Date.now() - t0) / 1000);
  const result: Result = {
    harness: "clients/desktop/scripts/perf/run.ts",
    started: started.toISOString(),
    git: { sha, dirty },
    machine: {
      host: hostname(),
      cpus: cpus()[0]?.model ?? "?",
      cores: cpus().length,
      memory_gb: Math.round(totalmem() / 2 ** 30),
      load_avg: loadavg().map((l) => Math.round(l * 100) / 100),
      node: process.version,
      browser: browser.version,
    },
    details,
    failures,
    metrics,
  };
  const stamp = started.toISOString().replace(/[-:]/g, "").replace(/\.\d+Z$/, "Z");
  const out = join(SCRATCH, "results", `${stamp}_${sha}.json`);
  writeFileSync(out, `${JSON.stringify(result, null, 2)}\n`);
  log(`${metrics.length} metrics, ${failures.length} failure(s), ${details.duration_s} s`);
  process.stdout.write(`${out}\n`);
  // The result keeps what the failed runs measured; the exit status says they failed.
  if (failures.length > 0) process.exitCode = 1;
}

main().catch((e) => {
  process.stderr.write(`[perf] ${(e as Error).stack ?? e}\n`);
  process.exit(1);
});
