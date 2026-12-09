// A minimal Chrome DevTools Protocol client over Node's built-in WebSocket,
// and the headless Chromium the harness drives: Playwright's
// chrome-headless-shell, started with its own throwaway profile.

import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { homedir } from "node:os";
import { join } from "node:path";

type Pending = { resolve: (v: unknown) => void; reject: (e: Error) => void; method: string };
type Listener = (params: Record<string, unknown>, sessionId: string | undefined) => void;

export class Cdp {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, Pending>();
  private listeners = new Map<string, Set<Listener>>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        result?: unknown;
        error?: { message: string };
        method?: string;
        params?: Record<string, unknown>;
        sessionId?: string;
      };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        if (msg.error) p.reject(new Error(`${p.method}: ${msg.error.message}`));
        else p.resolve(msg.result);
      } else if (msg.method) {
        for (const l of this.listeners.get(msg.method) ?? []) l(msg.params ?? {}, msg.sessionId);
      }
    });
    ws.addEventListener("close", () => {
      for (const p of this.pending.values()) p.reject(new Error(`${p.method}: the browser connection closed`));
      this.pending.clear();
    });
  }

  static async connect(url: string): Promise<Cdp> {
    const ws = new WebSocket(url);
    await new Promise<void>((resolve, reject) => {
      ws.addEventListener("open", () => resolve(), { once: true });
      ws.addEventListener("error", () => reject(new Error(`cannot connect to ${url}`)), { once: true });
    });
    return new Cdp(ws);
  }

  send<T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<T> {
    const id = this.nextId++;
    this.ws.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject, method });
    });
  }

  on(method: string, listener: Listener): () => void {
    const set = this.listeners.get(method) ?? new Set();
    set.add(listener);
    this.listeners.set(method, set);
    return () => set.delete(listener);
  }

  close(): void {
    this.ws.close();
  }
}

/** One page in its own browser context (fresh storage and cache), attached with a flat session. */
export class Page {
  readonly cdp: Cdp;
  readonly sessionId: string;
  readonly contextId: string;

  private constructor(cdp: Cdp, sessionId: string, contextId: string) {
    this.cdp = cdp;
    this.sessionId = sessionId;
    this.contextId = contextId;
  }

  static async open(cdp: Cdp, width: number, height: number): Promise<Page> {
    const { browserContextId } = await cdp.send<{ browserContextId: string }>("Target.createBrowserContext", { disposeOnDetach: true });
    const { targetId } = await cdp.send<{ targetId: string }>("Target.createTarget", { url: "about:blank", browserContextId, width, height });
    const { sessionId } = await cdp.send<{ sessionId: string }>("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(cdp, sessionId, browserContextId);
    await page.send("Page.enable");
    await page.send("Runtime.enable");
    await page.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    // A page in a background target has no focus otherwise, and key presses would not reach it.
    await page.send("Emulation.setFocusEmulationEnabled", { enabled: true });
    return page;
  }

  send<T = Record<string, unknown>>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    return this.cdp.send<T>(method, params, this.sessionId);
  }

  /** The value of an expression in the page, awaited when it is a promise; a thrown error rejects. */
  async eval<T>(expression: string, timeoutMs = 120_000): Promise<T> {
    const r = await this.send<{ result: { value?: unknown }; exceptionDetails?: { text: string; exception?: { description?: string } } }>(
      "Runtime.evaluate",
      { expression, awaitPromise: true, returnByValue: true, timeout: timeoutMs },
    );
    if (r.exceptionDetails) {
      throw new Error(`page: ${r.exceptionDetails.exception?.description ?? r.exceptionDetails.text}`);
    }
    return r.result.value as T;
  }

  /** A key press as the browser's input pipeline delivers it: keyDown with its text, then keyUp. */
  async press(key: string, opts: { shift?: boolean } = {}): Promise<void> {
    const code = /^[a-z]$/i.test(key) ? `Key${key.toUpperCase()}` : key;
    const vk = /^[a-z]$/i.test(key) ? key.toUpperCase().charCodeAt(0) : 0;
    const modifiers = opts.shift ? 8 : 0;
    await this.send("Input.dispatchKeyEvent", { type: "keyDown", key, code, text: key, unmodifiedText: key, windowsVirtualKeyCode: vk, modifiers });
    await this.send("Input.dispatchKeyEvent", { type: "keyUp", key, code, windowsVirtualKeyCode: vk, modifiers });
  }

  async close(): Promise<void> {
    await this.cdp.send("Target.disposeBrowserContext", { browserContextId: this.contextId }).catch(() => {});
  }
}

/** A TCP port nothing listens on now, picked by the kernel. */
export function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      srv.close(() => resolve(port));
    });
  });
}

/** Playwright's newest chrome-headless-shell, or the path in MP_PERF_CHROME. */
export function findChrome(): string {
  if (process.env.MP_PERF_CHROME) return process.env.MP_PERF_CHROME;
  const root = join(homedir(), ".cache", "ms-playwright");
  const dirs = readdirSync(root)
    .filter((d) => d.startsWith("chromium_headless_shell-"))
    .sort((a, b) => Number(b.split("-")[1]) - Number(a.split("-")[1]));
  if (dirs.length === 0) throw new Error(`no chromium_headless_shell-* under ${root}; set MP_PERF_CHROME`);
  return join(root, dirs[0], "chrome-headless-shell-linux64", "chrome-headless-shell");
}

export type Browser = { cdp: Cdp; proc: ChildProcess; version: string; stop: () => Promise<void> };

export async function launch(scratch: string): Promise<Browser> {
  const port = await freePort();
  const profile = mkdtempSync(join(scratch, "chrome-profile-"));
  const proc = spawn(
    findChrome(),
    [
      `--remote-debugging-port=${port}`,
      "--remote-debugging-address=127.0.0.1",
      `--user-data-dir=${profile}`,
      // As Playwright launches it by default: hosts with unprivileged user
      // namespaces disabled have no usable sandbox, and the harness loads
      // nothing but its own build from 127.0.0.1.
      "--no-sandbox",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--disable-background-networking",
      "--disable-background-timer-throttling",
      "--disable-backgrounding-occluded-windows",
      "--disable-renderer-backgrounding",
      "--disable-component-update",
      "--disable-default-apps",
      "--disable-sync",
      "--mute-audio",
      "--hide-scrollbars",
      "--window-size=1440,900",
      "--js-flags=--expose-gc",
      "about:blank",
    ],
    { stdio: ["ignore", "ignore", "pipe"] },
  );
  let stderr = "";
  proc.stderr?.on("data", (d: Buffer) => (stderr = (stderr + d.toString()).slice(-4000)));
  const deadline = Date.now() + 20_000;
  let info: { webSocketDebuggerUrl: string; Browser: string } | null = null;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (res.ok) {
        info = (await res.json()) as { webSocketDebuggerUrl: string; Browser: string };
        break;
      }
    } catch {
      // not listening yet
    }
    if (proc.exitCode !== null) break;
    await new Promise((r) => setTimeout(r, 100));
  }
  if (!info) {
    proc.kill("SIGKILL");
    throw new Error(`chrome-headless-shell did not open its debugging port ${port}: ${stderr}`);
  }
  const cdp = await Cdp.connect(info.webSocketDebuggerUrl);
  const stop = async () => {
    cdp.close();
    proc.kill("SIGTERM");
    await new Promise((r) => (proc.exitCode !== null ? r(null) : proc.once("exit", r)));
    rmSync(profile, { recursive: true, force: true });
  };
  return { cdp, proc, version: info.Browser, stop };
}
