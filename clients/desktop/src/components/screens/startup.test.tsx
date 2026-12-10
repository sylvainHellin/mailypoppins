import { screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { PREFS_KEY } from "@/app/prefs";
import { renderApp } from "@/test/render";
import { mock, simulateConfigAbsent } from "@/test/tauri-mock";
import type { ConnectError } from "@/lib/gui-types";

const PANES = ["sidebar", "list", "reader"] as const;
const shellShown = () => PANES.every((p) => document.querySelector(`[data-pane="${p}"]`) !== null);

/** A returning user: the last bootstrap served an account, as the prefs remember. */
function returning(): void {
  const prefs = JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}") as object;
  localStorage.setItem(PREFS_KEY, JSON.stringify({ ...prefs, hadAccounts: true }));
}

/** Whether a pane of the shell was ever added to the document, however briefly, since the call. */
function watchPanes(): () => boolean {
  let seen = document.querySelector("[data-pane]") !== null;
  const added = (n: Node) => n instanceof Element && (n.matches("[data-pane]") || n.querySelector("[data-pane]") !== null);
  const observer = new MutationObserver((records) => {
    for (const r of records) for (const n of r.addedNodes) seen ||= added(n);
  });
  observer.observe(document.body, { subtree: true, childList: true });
  return () => {
    for (const r of observer.takeRecords()) for (const n of r.addedNodes) seen ||= added(n);
    observer.disconnect();
    return seen;
  };
}

const failure: ConnectError = {
  kind: "unavailable",
  why: "nothing listens on the socket and the on-demand start timed out",
  socket: "/run/user/501/mailypoppins/daemon.sock",
  log: "/Users/me/.local/share/mailypoppins/logs/daemon.log",
  daemon_version: null,
  daemon_protocol: null,
};

const SLOW = { timeout: 10_000 };

describe("the start on a slow daemon", () => {
  it("draws the shell's sidebar, list and reader while the bootstrap is held back", async () => {
    returning();
    let bootstrapped = false;
    renderApp(1400, () => {
      mock.daemonDelayMs = 1500;
      mock.callObserver = {
        start() {},
        end() {},
        event: (type) => {
          if (type === "rebootstrapped") bootstrapped = true;
        },
      };
    });
    await waitFor(() => expect(shellShown()).toBe(true), SLOW);
    expect(bootstrapped).toBe(false);
    expect(screen.queryByText(/Connecting to the mailypoppins daemon/)).toBeNull();
    // The held answers arrive and fill the shell; the test also waits them out
    // so no late bootstrap reaches the next test's channel.
    await waitFor(() => expect(bootstrapped).toBe(true), SLOW);
    expect((await screen.findAllByRole("option", {}, SLOW)).length).toBeGreaterThan(0);
  });

  it("shows the connecting screen to a first run until the bootstrap, as before", async () => {
    let bootstrapped = false;
    renderApp(1400, () => {
      mock.daemonDelayMs = 600;
      mock.callObserver = {
        start() {},
        end() {},
        event: (type) => {
          if (type === "rebootstrapped") bootstrapped = true;
        },
      };
    });
    expect(await screen.findByText(/Connecting to the mailypoppins daemon/)).toBeInTheDocument();
    expect(document.querySelector("[data-pane]")).toBeNull();
    await waitFor(() => expect(bootstrapped).toBe(true), SLOW);
    expect((await screen.findAllByRole("option", {}, SLOW)).length).toBeGreaterThan(0);
  });
});

describe("the start screens show with no flash of the shell", () => {
  it("the daemon-unavailable screen", async () => {
    returning();
    const panesSeen = watchPanes();
    renderApp(1400, () => {
      mock.connection = { state: "failed", error: failure };
    });
    expect(await screen.findByRole("heading", { name: /daemon is not available/ })).toBeInTheDocument();
    expect(panesSeen()).toBe(false);
  });

  it("the version-mismatch screen", async () => {
    returning();
    const panesSeen = watchPanes();
    renderApp(1400, () => {
      mock.connection = { state: "failed", error: { ...failure, kind: "version_mismatch", daemon_version: "9.9.9" } };
    });
    expect(await screen.findByRole("heading", { name: /incompatible version/ })).toBeInTheDocument();
    expect(panesSeen()).toBe(false);
  });

  it("the first-run setup screen, through the bootstrap and the config's first read", async () => {
    const panesSeen = watchPanes();
    renderApp(1400, simulateConfigAbsent);
    expect(await screen.findByRole("heading", { name: "Set up mailypoppins" }, SLOW)).toBeInTheDocument();
    expect(panesSeen()).toBe(false);
  });
});
