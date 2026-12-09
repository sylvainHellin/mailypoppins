/// <reference types="vitest/config" />
import { defineConfig, searchForWorkspaceRoot } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import path from "node:path";
import process from "node:process";
import { fixtureGuard } from "./scripts/fixture-guard.ts";
const host = process.env.TAURI_DEV_HOST;

/**
 * The browser preview (`pnpm preview:browser`, docs/browser-preview.md): the
 * dev server alone, with `@/lib/tauri` answered by the fixture backend. A
 * build in this mode is refused, so no bundle can carry the backend.
 */
const PREVIEW_MODE = "browser";

/**
 * The performance harness's build (`pnpm perf`, scripts/perf/): the browser
 * preview's wiring in a minified production bundle, written only to the
 * directory MP_PERF_OUT names, which must lie outside this project, so
 * neither dist/ nor anything `tauri build` packs can hold the fixture.
 */
const PERF_MODE = "perf";

/** The perf build's output directory, refused unless it lies outside the project. */
function perfOutDir(): string {
  const out = process.env.MP_PERF_OUT;
  if (!out) throw new Error(`the ${PERF_MODE} mode builds only into the directory MP_PERF_OUT names, outside the project`);
  const resolved = path.resolve(out);
  const rel = path.relative(import.meta.dirname, resolved);
  if (rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel))) {
    throw new Error(`the ${PERF_MODE} build carries the fixture backend and may not be written inside the project (${resolved})`);
  }
  return resolved;
}

// https://vite.dev/config/
export default defineConfig(({ command, mode }) => {
  const preview = mode === PREVIEW_MODE;
  const perf = mode === PERF_MODE;
  if (preview && command === "build") {
    throw new Error(`the ${PREVIEW_MODE} mode is the dev server's browser preview and never builds a bundle`);
  }
  const src = path.resolve(import.meta.dirname, "./src");
  return {
    plugins: [react(), tailwindcss(), ...(perf ? [] : [fixtureGuard(src)])],
    resolve: {
      alias: [
        ...(preview || perf ? [{ find: /^@\/lib\/tauri$/, replacement: path.join(src, "fixture/preview.ts") }] : []),
        { find: "@", replacement: src },
      ],
    },
    ...(perf && command === "build" ? { build: { outDir: perfOutDir(), emptyOutDir: true } } : {}),

    // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
    //
    // 1. prevent Vite from obscuring rust errors
    clearScreen: false,
    // 2. tauri expects a fixed port, fail if that port is not available; the
    //    preview takes its own, so it runs beside `tauri dev`
    server: {
      port: preview ? 1430 : 1420,
      strictPort: true,
      host: preview ? undefined : host || false,
      hmr:
        host && !preview
          ? {
              protocol: "ws",
              host,
              port: 1421,
            }
          : undefined,
      watch: {
        // 3. tell Vite to ignore watching `src-tauri`
        ignored: ["**/src-tauri/**"],
      },
      // 4. beside the project, the one directory outside it that a module
      //    reads: src/fixture/preview.ts takes the reader policy from
      //    mp-core's parse.rs (a directory, since Vite checks a `?raw` id
      //    with its query, which no file entry matches)
      fs: {
        allow: [searchForWorkspaceRoot(import.meta.dirname), path.resolve(import.meta.dirname, "../../crates/mp-core/src")],
      },
    },

    test: {
      environment: "jsdom",
      setupFiles: ["./src/test/setup.ts"],
      css: false,
      include: ["src/**/*.test.{ts,tsx}", "scripts/**/*.test.ts"],
      // vitest's 5 s default times out dozens of tests at once when parallel
      // cargo builds push the load average past about 30; 20 s still catches a
      // real hang.
      testTimeout: 20_000,
      hookTimeout: 20_000,
    },
  };
});
