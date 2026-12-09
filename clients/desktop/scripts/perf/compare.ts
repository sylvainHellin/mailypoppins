// `pnpm perf:compare A.json B.json`: every metric of two harness results,
// before and after, with the change in percent, largest increase first.
// A timing also gets its calibrated change, measured in units of each run's
// calibration workload, which takes out how busy the host was; the sort
// uses it where there is one, since that is the number to trust.
// A metric either result or the current noisy.ts marks noisy is flagged;
// one present in only one result is listed after the table.

import { readFileSync } from "node:fs";
import { noisyReason } from "./noisy.ts";
import { calibrated, headline, metricKey, type Metric, type Result } from "./stats.ts";

const [a, b] = process.argv.slice(2);
if (!a || !b) {
  process.stderr.write("usage: pnpm perf:compare BEFORE.json AFTER.json\n");
  process.exit(2);
}
const load = (p: string) => JSON.parse(readFileSync(p, "utf8")) as Result;
const before = load(a);
const after = load(b);
const index = (r: Result) => new Map(r.metrics.map((m) => [metricKey(m), m]));
const ib = index(before);
const ia = index(after);

const pctChange = (x: number, y: number) => (x === y ? 0 : x === 0 ? Infinity * Math.sign(y) : ((y - x) / Math.abs(x)) * 100);

type Row = { name: string; scale: string; unit: string; before: number; after: number; change: number; cal: number | null; noisy: boolean };
const rows: Row[] = [];
for (const [k, mb] of ib) {
  const ma: Metric | undefined = ia.get(k);
  if (!ma) continue;
  const cb = calibrated(before, mb);
  const ca = calibrated(after, ma);
  const cal = cb === null || ca === null ? null : pctChange(cb, ca);
  const noisy = !!(mb.noisy || ma.noisy || noisyReason(mb));
  rows.push({ name: mb.name, scale: String(mb.scale ?? "-"), unit: mb.unit, before: headline(mb), after: headline(ma), change: pctChange(headline(mb), headline(ma)), cal, noisy });
}
const key = (r: Row) => r.cal ?? r.change;
rows.sort((p, q) => key(q) - key(p) || p.name.localeCompare(q.name));

const fmt = (v: number) => (Number.isInteger(v) ? String(v) : v.toFixed(Math.abs(v) >= 100 ? 1 : 2));
const pct = (c: number) => (Number.isFinite(c) ? `${c > 0 ? "+" : ""}${c.toFixed(1)}%` : c > 0 ? "+inf" : "-inf");
const table = [
  ["metric", "scale", "unit", "before", "after", "change", "calibrated", ""],
  ...rows.map((r) => [r.name, r.scale, r.unit, fmt(r.before), fmt(r.after), pct(r.change), r.cal === null ? "" : pct(r.cal), r.noisy ? "noisy" : ""]),
];
const widths = table[0].map((_, i) => Math.max(...table.map((r) => r[i].length)));
const line = (r: string[]) => r.map((c, i) => (i >= 3 && i <= 6 ? c.padStart(widths[i]) : c.padEnd(widths[i]))).join("  ").trimEnd();
const out = [`before ${a} (${before.git.sha}${before.git.dirty ? "+dirty" : ""})`, `after  ${b} (${after.git.sha}${after.git.dirty ? "+dirty" : ""})`, "", line(table[0])];
for (const r of table.slice(1)) out.push(line(r));
const only = (x: Map<string, Metric>, y: Map<string, Metric>) => [...x.keys()].filter((k) => !y.has(k));
const gone = only(ib, ia);
const added = only(ia, ib);
if (gone.length) out.push("", `only before: ${gone.join(", ")}`);
if (added.length) out.push("", `only after: ${added.join(", ")}`);
for (const [label, r] of [["before", before], ["after", after]] as const) {
  for (const f of r.failures) out.push(`${label} failure (${f.group}, scale ${f.scale ?? "-"}): ${f.reason}`);
}
process.stdout.write(`${out.join("\n")}\n`);
