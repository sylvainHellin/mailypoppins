// Fail a build that carries test-only code into what ships.
//
// - dist/, the frontend bundle: the fixture backend (src/fixture/), which only
//   the tests and the browser preview may load, and any JS side of the
//   end-to-end tests' WebDriver (`@wdio/*`, its `__wdio*` globals, a
//   `plugin:wdio` command). `pnpm build` runs this after `vite build`, and
//   `tauri build` runs `pnpm build`. The build's own guard for the fixture is
//   scripts/fixture-guard.ts, which fails `vite build` on any module under
//   src/fixture/; this scan is the backstop behind it.
// - With `--app`, the executables of a built app (Contents/MacOS/*) or one
//   binary: the `e2e` cargo feature's embedded WebDriver server
//   (tauri-plugin-wdio-webdriver) and its window hooks (src-tauri/src/e2e.rs).
//   src-tauri/src/lib.rs refuses the feature in a release build, and
//   scripts/bundle.ts runs this on the app it built: the backstop for a
//   `--debug` bundle, or a release profile with debug assertions on.
//
// - The size of dist/: the entry chunk, and all the JS the window loads
//   before its first paint (the entry and its static imports), each against
//   its `BUDGET`, raw and gzip. The dialogs, wizards and secondary views load
//   on demand (src/components/shell/lazy.tsx); a static
//   import that pulls one back into the entry fails the build here.
//
//   node scripts/check-bundle.ts                checks dist/, fails without a build
//   node scripts/check-bundle.ts --dist <dir>   checks that build output instead
//   node scripts/check-bundle.ts --app <path>   checks that .app or binary instead

import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, posix, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

type Size = { raw: number; gzip: number };

/** Bytes, set just above the build they were measured on: raise one only for weight the first screen needs. */
export const BUDGET: { entry: Size; prePaint: Size } = {
  entry: { raw: 500_000, gzip: 151_000 },
  prePaint: { raw: 860_000, gzip: 266_000 },
};

/** The JS chunks of a build, paths relative to dist/, and the ones loaded before the first paint. */
export type Measure = { entry: string; prePaint: string[]; chunks: ({ file: string } & Size)[] };

/** The chunks a chunk imports statically (`import … from "./x.js"`, `import "./x.js"`), never `import("./x.js")`. */
function staticImports(code: string): string[] {
  const found = code.matchAll(/(?:^|[;}\s])(?:import|export)\s*(?:[\w*{$][^"'`;]*?from\s*)?["'](\.{1,2}\/[^"']+)["']/g);
  return [...found].map((m) => m[1]);
}

/** Size every JS chunk of a build and follow the entry's static imports from index.html. */
export function measureDist(dir: string): Measure {
  const files = readdirSync(dir, { recursive: true, encoding: "utf8" })
    .map((f) => f.split("\\").join("/"))
    .filter((f) => f.endsWith(".js"))
    .sort();
  const chunks = files.map((file) => {
    const bytes = readFileSync(join(dir, file));
    return { file, raw: bytes.length, gzip: gzipSync(bytes, { level: 9 }).length };
  });
  const html = readFileSync(join(dir, "index.html"), "utf8");
  const tag = (re: RegExp) => [...html.matchAll(re)].map((m) => m[1].replace(/^\//, ""));
  const [entry] = tag(/<script\b[^>]*\btype="module"[^>]*\bsrc="([^"]+)"/g);
  if (!entry) throw new Error(`${join(dir, "index.html")} loads no module script`);
  // What index.html preloads loads before the paint as well.
  const queue = [entry, ...tag(/<link\b[^>]*\brel="modulepreload"[^>]*\bhref="([^"]+)"/g)];
  // A name dist/ does not hold (a stale index.html, a base path) would sum to 0 B and pass.
  const absent = queue.filter((file) => !files.includes(file));
  if (absent.length > 0) throw new Error(`${join(dir, "index.html")} loads ${absent.join(", ")}, which dist/ does not hold`);
  const prePaint = new Set<string>();
  while (queue.length > 0) {
    const file = queue.shift() as string;
    if (prePaint.has(file) || !files.includes(file)) continue;
    prePaint.add(file);
    const code = readFileSync(join(dir, file), "utf8");
    queue.push(...staticImports(code).map((spec) => posix.join(posix.dirname(file), spec)));
  }
  return { entry, prePaint: [...prePaint], chunks };
}

/** One line per limit the build is over; none when it fits. */
export function checkBudget(m: Measure, budget: typeof BUDGET): string[] {
  const size = (files: string[]): Size =>
    m.chunks
      .filter((c) => files.includes(c.file))
      .reduce((sum, c) => ({ raw: sum.raw + c.raw, gzip: sum.gzip + c.gzip }), { raw: 0, gzip: 0 });
  const parts = [
    { what: "the entry chunk", size: size([m.entry]), limit: budget.entry },
    { what: "the JS loaded before the first paint", size: size(m.prePaint), limit: budget.prePaint },
  ];
  return parts.flatMap(({ what, size, limit }) =>
    (["raw", "gzip"] as const)
      .filter((k) => size[k] > limit[k])
      .map((k) => `${what} is ${size[k]} B ${k}, over its budget of ${limit[k]} B`),
  );
}

/** The chunk table, the ones loaded before the first paint marked. */
function table(m: Measure): string {
  const kB = (n: number) => `${(n / 1000).toFixed(2)} kB`.padStart(11);
  const rows = [...m.chunks].sort((a, b) => b.gzip - a.gzip);
  const width = Math.max(...rows.map((c) => c.file.length));
  return rows
    .map((c) => `  ${m.prePaint.includes(c.file) ? "*" : " "} ${c.file.padEnd(width)} ${kB(c.raw)} raw ${kB(c.gzip)} gzip`)
    .join("\n");
}

/** What a check looks for: strings only that code holds, which survive minification or `strip`. */
type Markers = { what: string; strings: string[] };

const FIXTURE: Markers = {
  what: "the fixture backend",
  strings: ["the fixture backend does not answer", "fixture-instance-1", "mpFixture"],
};
const WDIO_JS: Markers = {
  what: "the end-to-end tests' WebDriver JS",
  strings: ["__wdio", "plugin:wdio", "@wdio/"],
};
const WDIO_NATIVE: Markers = {
  what: "the e2e feature's WebDriver server",
  // The plugin's name and port variable, and e2e.rs's WebKit switch.
  strings: ["wdio-webdriver", "TAURI_WEBDRIVER_PORT", "_setWindowOcclusionDetectionEnabled"],
};

function fail(message: string): never {
  console.error(`check-bundle: ${message}`);
  process.exit(1);
}

/** A path relative to the working directory when it is under it, else as given. */
function shown(file: string): string {
  const path = relative(process.cwd(), file);
  return path.startsWith("..") ? file : path;
}

/** `<file>: "<marker>"` for each marker of each set found in each file. */
function scan(files: string[], sets: Markers[]): { what: string; hit: string }[] {
  return files.flatMap((file) => {
    const bytes = readFileSync(file);
    return sets.flatMap(({ what, strings }) =>
      strings.filter((s) => bytes.includes(s)).map((s) => ({ what, hit: `${shown(file)}: "${s}"` })),
    );
  });
}

function report(files: string[], sets: Markers[], where: string): void {
  const found = scan(files, sets);
  if (found.length > 0) {
    const whats = [...new Set(found.map((f) => f.what))].join(" and ");
    fail(`${where} carries ${whats}:\n  ${found.map((f) => f.hit).join("\n  ")}`);
  }
  console.log(`check-bundle: ${files.length} files in ${where}, none carries ${sets.map((s) => s.what).join(" or ")}`);
}

function budget(dir: string): void {
  let m: Measure;
  try {
    m = measureDist(dir);
  } catch (e) {
    fail(`cannot measure the bundle at ${dir}: ${String(e)}`);
  }
  const over = checkBudget(m, BUDGET);
  const pre = m.chunks.filter((c) => m.prePaint.includes(c.file));
  const sum = (k: keyof Size) => pre.reduce((n, c) => n + c[k], 0);
  console.log(table(m));
  if (over.length > 0) fail(`over the size budget in scripts/check-bundle.ts:\n  ${over.join("\n  ")}`);
  console.log(
    `check-bundle: ${pre.length} chunk(s) load before the first paint, ${sum("raw")} B raw, ${sum("gzip")} B gzip, within the budget`,
  );
}

function main(args: string[]): void {
  const at = args.indexOf("--app");
  if (at !== -1) {
    const app = args[at + 1];
    if (!app) fail("--app needs the path of a .app or a binary");
    let files: string[];
    try {
      const macos = join(app, "Contents", "MacOS");
      files = statSync(app).isDirectory()
        ? readdirSync(macos).map((f) => join(macos, f)).filter((f) => statSync(f).isFile())
        : [app];
    } catch (e) {
      fail(`no app to check at ${app}: ${String(e)}`);
    }
    if (files.length === 0) fail(`${app} holds no executable`);
    report(files, [WDIO_NATIVE], app);
  } else {
    const d = args.indexOf("--dist");
    const rest = args.filter((_, i) => d === -1 || (i !== d && i !== d + 1));
    if (rest.length > 0) fail(`unknown argument ${rest.join(" ")}`);
    if (d !== -1 && !args[d + 1]) fail("--dist needs the path of a build");
    const dist = d !== -1 ? resolve(args[d + 1]) : join(dirname(fileURLToPath(import.meta.url)), "..", "dist");
    let files: string[];
    try {
      files = readdirSync(dist, { recursive: true, encoding: "utf8" })
        .filter((f) => /\.(js|html)$/.test(f))
        .map((f) => join(dist, f));
    } catch (e) {
      fail(`no bundle to check at ${dist}: ${String(e)}`);
    }
    if (files.length === 0) fail(`${dist} holds no .js or .html file`);
    report(files, [FIXTURE, WDIO_JS], shown(dist));
    budget(dist);
  }
}

// Run as a script, not when a test imports it.
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
