// `node scripts/perf/startup-trace.ts <perf dist> [scales] [runs]`: where
// the startup time of the perf bundle goes, for the findings of a unit, not
// for scoring. Loads the page as `pnpm perf` does (probe and generated
// mailbox), records a Chromium trace with the JS sampler from navigation to
// the settled startup, and prints per scale: each fixture invoke with its
// start, end and answer bytes (the waterfall), the long tasks with what ran
// in them (trace event kinds and the top JS functions by self time), and the
// main thread's totals by kind. The full breakdown goes to a JSON file
// beside the dist.

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { launch, Page } from "./cdp.ts";
import { serve } from "./serve.ts";

const HERE = import.meta.dirname;
const [dist, scalesArg = "1000,10000,50000", runsArg = "1"] = process.argv.slice(2);
if (!dist) throw new Error("usage: startup-trace.ts <perf dist> [scales] [runs]");
const SCALES = scalesArg.split(",").map(Number);
const RUNS = Number(runsArg);
const PROBE = readFileSync(join(HERE, "page", "probe.js"), "utf8");
const GEN = readFileSync(join(HERE, "page", "fixture-gen.js"), "utf8");

// Between the probe and the generator: tees the fixture's call observer
// into a log of every invoke with its times and answer.
const TEE = `(() => {
  if (window.top !== window) return;
  const P = window.__perf;
  P.wf = [];
  const attach = P.attach;
  P.attach = (backend) => {
    attach(backend);
    const inner = backend.mock.callObserver;
    const open = new Map();
    backend.mock.callObserver = {
      start(cmd) { const e = { cmd, start: performance.now(), end: null, result: undefined }; P.wf.push(e); (open.get(cmd) ?? open.set(cmd, []).get(cmd)).push(e); inner.start(cmd); },
      end(cmd, result) { const e = open.get(cmd)?.shift(); if (e) { e.end = performance.now(); e.result = result; } inner.end(cmd, result); },
    };
  };
  P.waterfall = () => P.wf.map((e) => { let bytes = 0; try { const s = JSON.stringify(e.result); bytes = s === undefined ? 0 : new TextEncoder().encode(s).length; } catch { bytes = -1; } return { cmd: e.cmd, start: e.start, end: e.end, bytes }; });
})();`;

const CATS = [
  "devtools.timeline",
  "disabled-by-default-devtools.timeline",
  "v8.execute",
  "v8",
  "blink.user_timing",
  "loading",
  "disabled-by-default-v8.cpu_profiler",
].join(",");

type Ev = { name: string; cat: string; ph: string; ts: number; dur?: number; pid: number; tid: number; args?: Record<string, any>; id?: string };

async function trace(page: Page, url: string, scale: number) {
  const events: Ev[] = [];
  const off = page.cdp.on("Tracing.dataCollected", (p, sid) => {
    if (sid === page.sessionId) events.push(...(p.value as Ev[]));
  });
  const done = new Promise<void>((r) => {
    const o = page.cdp.on("Tracing.tracingComplete", (_p, sid) => {
      if (sid === page.sessionId) {
        o();
        r();
      }
    });
  });
  await page.send("Page.addScriptToEvaluateOnNewDocument", { source: `window.__mpPerf = ${JSON.stringify({ scale, seed: 20261209 })};\n${PROBE}\n${TEE}\n${GEN}` });
  await page.send("Tracing.start", { categories: CATS, transferMode: "ReportEvents" });
  await page.send("Page.navigate", { url });
  const s = await page.eval<Record<string, any>>(`__perf.waitStartup(500, ${Math.max(30_000, scale * 4)})`, 600_000);
  const wf = await page.eval<{ cmd: string; start: number; end: number | null; bytes: number }[]>("__perf.waterfall()");
  const lts = await page.eval<[number, number][]>("__perf.longtasks");
  await page.send("Tracing.end");
  await done;
  off();
  // What a windowed first list would save the webview: decoding the inbox
  // answer as Tauri's IPC does (JSON text to objects), whole and cut to its
  // first 200 rows, the median of 5 rounds each.
  const decode = await page.eval<Record<string, number>>(`(() => {
    const list = __perf.list;
    const med = (f) => { const xs = []; for (let i = 0; i < 5; i++) { const t = performance.now(); f(); xs.push(performance.now() - t); } return xs.sort((a, b) => a - b)[2]; };
    const whole = JSON.stringify(list);
    const window = JSON.stringify({ ...list, rows: list.rows.slice(0, 200) });
    return { wholeBytes: new TextEncoder().encode(whole).length, wholeParseMs: med(() => JSON.parse(whole)), windowBytes: new TextEncoder().encode(window).length, windowParseMs: med(() => JSON.parse(window)) };
  })()`);
  return { s, wf, lts, events, decode };
}

function analyse(events: Ev[], interactive: number) {
  // The renderer main thread: the one that ran the navigationStart mark.
  const nav = events.find((e) => e.name === "navigationStart" && e.cat.includes("blink.user_timing"));
  if (!nav) throw new Error("no navigationStart in the trace");
  const { pid, tid } = nav;
  const t0 = nav.ts;
  const rel = (ts: number) => (ts - t0) / 1000;
  const main = events.filter((e) => e.pid === pid && e.tid === tid && e.ph === "X" && e.dur !== undefined);
  const tasks = main.filter((e) => e.name === "RunTask" || e.name === "ThreadControllerImpl::RunTask");
  // Samples of the JS sampler: ProfileChunk events carry nodes and time deltas.
  const nodes = new Map<number, { fn: string; url: string; line: number }>();
  const samples: { t: number; node: number }[] = [];
  let lastTs: number | null = null;
  for (const e of events.filter((e) => e.name === "ProfileChunk" && e.pid === pid)) {
    const d = e.args?.data;
    for (const n of d?.cpuProfile?.nodes ?? []) nodes.set(n.id, { fn: n.callFrame.functionName || "(anonymous)", url: (n.callFrame.url ?? "").split("/").pop() ?? "", line: n.callFrame.lineNumber });
    const ids: number[] = d?.cpuProfile?.samples ?? [];
    const deltas: number[] = d?.timeDeltas ?? [];
    if (lastTs === null) {
      const prof = events.find((x) => x.name === "Profile" && x.pid === pid && x.id === e.id);
      lastTs = prof?.args?.data?.startTime ?? e.ts;
    }
    for (let i = 0; i < ids.length; i++) {
      lastTs! += deltas[i] ?? 0;
      samples.push({ t: rel(lastTs!), node: ids[i] });
    }
  }
  const window = (from: number, to: number) => {
    const kinds: Record<string, number> = {};
    for (const e of main) {
      const s = rel(e.ts);
      if (s < from || s >= to || e.name === "RunTask" || e.name === "ThreadControllerImpl::RunTask") continue;
      kinds[e.name] = (kinds[e.name] ?? 0) + e.dur! / 1000;
    }
    const fns: Record<string, number> = {};
    const inWin = samples.filter((x) => x.t >= from && x.t < to);
    for (let i = 0; i < inWin.length; i++) {
      const n = nodes.get(inWin[i].node);
      if (!n) continue;
      const dt = i + 1 < inWin.length ? inWin[i + 1].t - inWin[i].t : 0;
      const k = `${n.fn} ${n.url}:${n.line}`;
      fns[k] = (fns[k] ?? 0) + dt;
    }
    const top = (o: Record<string, number>, n: number) =>
      Object.entries(o)
        .sort((a, b) => b[1] - a[1])
        .slice(0, n)
        .map(([k, v]) => [k, Math.round(v * 10) / 10] as const);
    return { kinds: top(kinds, 14), fns: top(fns, 14) };
  };
  const long = tasks
    .filter((e) => e.dur! > 50_000 && rel(e.ts) <= interactive + 1)
    .map((e) => ({ start: Math.round(rel(e.ts)), dur: Math.round(e.dur! / 1000), ...window(rel(e.ts), rel(e.ts) + e.dur! / 1000) }));
  const busy = tasks.filter((e) => rel(e.ts) >= 0 && rel(e.ts) <= interactive).reduce((a, e) => a + e.dur! / 1000, 0);
  return { busy: Math.round(busy), long, whole: window(0, interactive) };
}

const server = await serve(dist);
const browser = await launch("/var/tmp/mp-perf-startup");
const out: Record<string, unknown[]> = {};
try {
  // One untraced load first, as `pnpm perf`'s later loads: the browser's
  // code cache and the renderer's locale data warm, so the first traced
  // load does not carry a cold start the harness's median does not see.
  {
    const page = await Page.open(browser.cdp, 1440, 900);
    try {
      await page.send("Page.addScriptToEvaluateOnNewDocument", { source: `window.__mpPerf = ${JSON.stringify({ scale: SCALES[0], seed: 20261209 })};\n${PROBE}\n${GEN}` });
      await page.send("Page.navigate", { url: server.url });
      await page.eval(`__perf.waitStartup(500, ${Math.max(30_000, SCALES[0] * 4)})`, 600_000);
    } finally {
      await page.close();
    }
  }
  for (const scale of SCALES) {
    for (let run = 0; run < RUNS; run++) {
      const page = await Page.open(browser.cdp, 1440, 900);
      try {
        const { s, wf, lts, events, decode } = await trace(page, server.url, scale);
        const a = analyse(events, s.interactive);
        // The startup's phases: the page before the generator, the
        // generator, the app up to the subscribe answer, the bootstrap's
        // render up to the first load, the fixture answering the loads, and
        // the list's answer to the painted first row.
        const sub = wf.find((w) => w.cmd === "subscribe_events");
        const list = wf.find((w) => w.cmd === "list_messages");
        const phases =
          sub?.end != null && list?.end != null
            ? {
                page: s.fixtureStart,
                generator: s.fixtureReady - s.fixtureStart,
                toSubscribed: sub.end - s.fixtureReady,
                bootstrapToLoads: list.start - sub.end,
                fixtureLoads: list.end - list.start,
                answerToRow: s.firstRowPaint - list.end,
              }
            : null;
        const round = (o: Record<string, number> | null) => (o ? Object.fromEntries(Object.entries(o).map(([k, v]) => [k, Math.round(v * 10) / 10])) : null);
        const r = { scale, run, startup: s, phases: round(phases), decode: round(decode), longtasksProbe: lts, waterfall: wf.map((w) => ({ ...w, start: Math.round(w.start), end: w.end === null ? null : Math.round(w.end) })), ...a };
        (out[scale] ??= []).push(r);
        const p = (x: unknown) => process.stdout.write(`${typeof x === "string" ? x : JSON.stringify(x)}\n`);
        p(`== scale ${scale} run ${run}: fixture ${Math.round(s.fixtureStart)}..${Math.round(s.fixtureReady)} fcp ${Math.round(s.fcp)} row ${Math.round(s.firstRowDom)}/${Math.round(s.firstRowPaint)} interactive ${Math.round(s.interactive)} commits ${s.commits} main-thread busy ${a.busy} ms`);
        p(`phases ${JSON.stringify(r.phases)}`);
        p(`decode ${JSON.stringify(r.decode)}`);
        p("waterfall (cmd start end bytes):");
        for (const w of r.waterfall) if (w.start <= s.interactive) p(`  ${w.cmd} ${w.start} ${w.end} ${w.bytes}`);
        p("long tasks:");
        for (const l of a.long) {
          p(`  @${l.start} ${l.dur} ms`);
          p(`    kinds ${JSON.stringify(l.kinds.slice(0, 8))}`);
          p(`    fns ${JSON.stringify(l.fns.slice(0, 8))}`);
        }
        p(`whole kinds ${JSON.stringify(a.whole.kinds.slice(0, 10))}`);
        p(`whole fns ${JSON.stringify(a.whole.fns.slice(0, 12))}`);
      } finally {
        await page.close();
      }
    }
  }
} finally {
  await browser.stop();
  await server.close();
}
const file = join(dist, "..", `startup-trace-${Date.now()}.json`);
writeFileSync(file, JSON.stringify(out));
process.stdout.write(`${file}\n`);
