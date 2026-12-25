// Why an account's last sync failed, in the sidebar as in the TUI's (SYN-05).
// A change made while the server cannot be reached waits in the queue without
// an end, a wrong certificate included, so the reason has to stand somewhere.
import { describe, expect, it } from "vitest";
import { render } from "@testing-library/react";
import { reducer, type Action } from "@/app/reducer";
import { sidebarModel } from "@/components/sidebar/AppSidebar";
import { SyncFailure } from "@/components/sidebar/SyncFailure";
import type { AppState } from "@/app/state";
import { fixtures } from "@/test/tauri-mock";
import { flatState } from "@/test/prefs";

const CERTIFICATE = "Failed to connect to IMAP server: certificate verify failed";

function booted(reason: string | null): AppState {
  const bootstrap = structuredClone(fixtures.bootstrap);
  const work = bootstrap.snapshot.accounts.find((a) => a.name === "work");
  if (work && reason) work.sync_health = { ...work.sync_health, state: "failed", reason };
  return reducer(flatState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap } });
}

const tick = (error: string | null, revision: number): Action => ({
  type: "gui_event",
  event: {
    type: "event",
    event: {
      instance_id: "fixture-instance-1",
      revision,
      kind: "sync.completed",
      payload: {
        account: "work", severity: error ? "error" : "ok", saved: 0, skipped: 0, flags_updated: 0, pruned: 0,
        prunes_deferred: 0, uid_rebound: 0, uidvalidity_resets: 0, bodies_truncated: 0, non_converging: [],
        failed_mutations: 0, error,
      },
    },
  },
});

const failure = (s: AppState, account = "work") => sidebarModel(s).find((a) => a.name === account)?.syncFailure;

describe("why the last sync failed", () => {
  it("is read from the bootstrap, so a window opened later knows it too", () => {
    expect(failure(booted(CERTIFICATE))).toBe(CERTIFICATE);
    expect(failure(booted(null))).toBeNull();
  });

  it("follows each sync of the account and goes with one that worked", () => {
    const before = booted(null);
    let s = reducer(before, tick(CERTIFICATE, 101));
    expect(failure(s)).toBe(CERTIFICATE);
    // The other account's own failure, which the fixture gives it, stays its own.
    expect(failure(before, "home")).not.toBeNull();
    expect(failure(s, "home")).toBe(failure(before, "home"));
    s = reducer(s, tick("no route to host", 102));
    expect(failure(s)).toBe("no route to host");
    expect(failure(reducer(s, tick(null, 103)))).toBeNull();
  });

  it("shows under the account, and nothing without a failure", () => {
    const { container, rerender } = render(<ul><SyncFailure reason={CERTIFICATE} /></ul>);
    expect(container.textContent).toContain("Last sync failed");
    expect(container.textContent).toContain(CERTIFICATE);
    rerender(<ul><SyncFailure reason={null} /></ul>);
    expect(container.textContent).toBe("");
  });
});
