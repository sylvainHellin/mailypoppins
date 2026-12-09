// The production bundle's size: raw and gzip bytes per chunk, and the bytes
// index.html makes the browser load before the first paint (the entry
// script, its modulepreloads and the stylesheets).

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { gzipSync } from "node:zlib";
import { single, type Metric } from "./stats.ts";

/** A chunk's name without Vite's content hash: `assets/index-B2x9a.js` is `assets/index.js`. */
export const stableName = (file: string) => file.replace(/-[A-Za-z0-9_-]{8}(\.[a-z0-9]+)$/, "$1");

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((f) => {
    const p = join(dir, f);
    return statSync(p).isDirectory() ? files(p) : [p];
  });
}

export function bundleMetrics(dist: string): { metrics: Metric[]; chunks: { file: string; raw: number; gzip: number }[] } {
  const chunks = files(dist)
    .filter((p) => /\.(js|css|html|wasm)$/.test(p))
    .map((p) => {
      const body = readFileSync(p);
      return { file: relative(dist, p), raw: body.length, gzip: gzipSync(body, { level: 9 }).length };
    })
    .sort((a, b) => b.raw - a.raw);
  const html = readFileSync(join(dist, "index.html"), "utf8");
  const early = new Set(["index.html"]);
  for (const m of html.matchAll(/<(?:script[^>]*\ssrc|link[^>]*\shref)="\/?([^"]+\.(?:js|css))"/g)) early.add(m[1]);
  const metrics: Metric[] = [];
  const named = new Map<string, number>();
  for (const c of chunks) {
    let name = stableName(c.file);
    const seen = named.get(name) ?? 0;
    named.set(name, seen + 1);
    if (seen > 0) name = `${name}#${seen + 1}`;
    metrics.push(single(`bundle.chunk.raw ${name}`, null, "B", c.raw), single(`bundle.chunk.gzip ${name}`, null, "B", c.gzip));
  }
  const sum = (xs: typeof chunks, k: "raw" | "gzip") => xs.reduce((a, c) => a + c[k], 0);
  const first = chunks.filter((c) => early.has(c.file));
  metrics.push(
    single("bundle.total.raw", null, "B", sum(chunks, "raw")),
    single("bundle.total.gzip", null, "B", sum(chunks, "gzip")),
    single("bundle.before_first_paint.raw", null, "B", sum(first, "raw")),
    single("bundle.before_first_paint.gzip", null, "B", sum(first, "gzip")),
    single("bundle.chunks", null, "count", chunks.length),
  );
  return { metrics, chunks };
}
