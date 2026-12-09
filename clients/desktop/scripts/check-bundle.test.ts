import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { gzipSync } from "node:zlib";
import { describe, expect, it } from "vitest";
import { BUDGET, checkBudget, measureDist } from "./check-bundle";

const script = path.resolve(import.meta.dirname, "check-bundle.ts");

/** A dist/ as `vite build` writes it: index.html, the entry, its static imports and a lazy chunk. */
function dist(files: Record<string, string>): string {
  const dir = mkdtempSync(path.join(tmpdir(), "check-bundle-"));
  mkdirSync(path.join(dir, "assets"));
  for (const [name, text] of Object.entries(files)) writeFileSync(path.join(dir, name), text);
  return dir;
}

const html = `<!doctype html><html><head>
<script type="module" crossorigin src="/assets/index-A1.js"></script>
<link rel="modulepreload" crossorigin href="/assets/vendor-B2.js">
<link rel="stylesheet" crossorigin href="/assets/index-C3.css">
</head><body><div id="root"></div></body></html>`;

describe("the bundle's size budget", () => {
  it("counts the entry and its static imports before the first paint, never a lazy chunk", () => {
    const entry = `import{a as b}from"./vendor-B2.js";import"./shared-D4.js";const l=()=>import("./Lazy-E5.js");b(l);`;
    const dir = dist({
      "index.html": html,
      "assets/index-A1.js": entry,
      "assets/vendor-B2.js": `export const a=x=>x;`,
      "assets/shared-D4.js": `import"./vendor-B2.js";console.log(1);`,
      "assets/Lazy-E5.js": `import{a}from"./vendor-B2.js";export default a;`,
      "assets/index-C3.css": `body{}`,
    });
    const m = measureDist(dir);
    expect(m.entry).toBe("assets/index-A1.js");
    expect([...m.prePaint].sort()).toEqual(["assets/index-A1.js", "assets/shared-D4.js", "assets/vendor-B2.js"]);
    const row = m.chunks.find((c) => c.file === "assets/index-A1.js");
    expect(row?.raw).toBe(Buffer.byteLength(entry));
    expect(row?.gzip).toBe(gzipSync(entry, { level: 9 }).length);
    expect(m.chunks.map((c) => c.file)).toContain("assets/Lazy-E5.js");
    expect(m.chunks.map((c) => c.file)).not.toContain("assets/index-C3.css");
  });

  it("fails an entry or a first paint over its limit, raw or gzip, and passes one under it", () => {
    const m = {
      entry: "assets/index.js",
      prePaint: ["assets/index.js", "assets/vendor.js"],
      chunks: [
        { file: "assets/index.js", raw: 1000, gzip: 300 },
        { file: "assets/vendor.js", raw: 500, gzip: 200 },
        { file: "assets/Lazy.js", raw: 90_000, gzip: 30_000 },
      ],
    };
    const fits = { entry: { raw: 1000, gzip: 300 }, prePaint: { raw: 1500, gzip: 500 } };
    expect(checkBudget(m, fits)).toEqual([]);
    expect(checkBudget(m, { ...fits, entry: { raw: 1000, gzip: 299 } })).toEqual([
      "the entry chunk is 300 B gzip, over its budget of 299 B",
    ]);
    expect(checkBudget(m, { ...fits, prePaint: { raw: 1499, gzip: 500 } })).toEqual([
      "the JS loaded before the first paint is 1500 B raw, over its budget of 1499 B",
    ]);
  });

  it("fails a build whose index.html loads or preloads a chunk dist/ does not hold, rather than measure nothing", () => {
    const stale = html.replace("index-A1.js", "index-Z9.js");
    const missing = dist({ "index.html": stale, "assets/index-A1.js": `import"./vendor-B2.js";`, "assets/vendor-B2.js": "" });
    expect(() => measureDist(missing)).toThrow(/assets\/index-Z9\.js/);
    const run = spawnSync(process.execPath, [script, "--dist", missing], { encoding: "utf8" });
    expect(run.status).toBe(1);
    expect(run.stderr).toMatch(/cannot measure the bundle .*assets\/index-Z9\.js/);

    const preload = dist({ "index.html": html, "assets/index-A1.js": `console.log(1);` });
    expect(() => measureDist(preload)).toThrow(/assets\/vendor-B2\.js/);
  });

  it("makes the build fail when the entry outgrows the budget", () => {
    // Random bytes, hex: gzip cannot shrink them below half.
    const big = `console.log("${randomBytes(BUDGET.entry.gzip).toString("hex")}");`;
    const over = dist({ "index.html": html, "assets/index-A1.js": `import"./vendor-B2.js";${big}`, "assets/vendor-B2.js": "" });
    const run = spawnSync(process.execPath, [script, "--dist", over], { encoding: "utf8" });
    expect(run.status).toBe(1);
    expect(run.stderr).toMatch(/the entry chunk is .* over its budget/);

    const small = dist({ "index.html": html, "assets/index-A1.js": `import"./vendor-B2.js";`, "assets/vendor-B2.js": "" });
    const ok = spawnSync(process.execPath, [script, "--dist", small], { encoding: "utf8" });
    expect(ok.stderr).toBe("");
    expect(ok.status).toBe(0);
    expect(ok.stdout).toMatch(/before the first paint/);
  });
});
