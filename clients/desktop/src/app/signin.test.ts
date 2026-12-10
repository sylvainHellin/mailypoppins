import { describe, expect, it } from "vitest";
import { reducer, type Action } from "@/app/reducer";
import { deviceCodeOf, droppedLine, storedTokenLine } from "@/app/signin";
import { DEFAULT_PREFS, initialState, needsSetup, screenFor, type AppState } from "@/app/state";
import { fixtures, DEVICE_CODE_MESSAGE } from "@/test/tauri-mock";
import type { ConfigSnapshot } from "@/lib/gui-types";
import type { OperationStatus } from "@/protocol/types";

const run = (s: AppState, ...actions: Action[]) => actions.reduce(reducer, s);

function booted(): AppState {
  return run(initialState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap: fixtures.bootstrap } });
}

function envelope(kind: string, payload: unknown, revision = 900): Action {
  return { type: "gui_event", event: { type: "event", event: { instance_id: fixtures.bootstrap.instance_id, revision, kind, payload } } };
}

const progress = (id: string) => envelope("operation.progress", { operation_id: id, phase: "device_code", done: 0, total: null, message: DEVICE_CODE_MESSAGE }, 901);
const stored = { stored: true, account: "home", kind: "graph", key: "oauth2-token-home" };

describe("the sign-in model", () => {
  it("reads the code from its own operation's progress and settles stored", () => {
    let s = run(booted(), { type: "sign_in_requested", token: 1, account: "home" }, { type: "sign_in_started", token: 1, operation_id: "op-1" });
    expect(s.overlay).toBe("device_code");
    s = run(s, progress("op-other"));
    expect(deviceCodeOf(s)).toBeNull();
    s = run(s, progress("op-1"));
    expect(deviceCodeOf(s)).toEqual({ url: "https://microsoft.com/devicelogin", code: "FXTR-CODE" });
    s = run(s, envelope("operation.finished", { operation_id: "op-1", state: "succeeded", result: stored }, 902));
    expect(s.signIn?.outcome).toEqual({ kind: "stored", text: storedTokenLine("home") });
    expect(s.progress["op-1"]).toBeUndefined();
    s = run(s, { type: "sign_in_closed" });
    expect(s.signIn).toBeNull();
    expect(s.overlay).toBeNull();
  });

  it("a finish that overtook the start's answer settles it once the id is known", () => {
    let s = run(booted(), { type: "sign_in_requested", token: 1, account: "home" });
    s = run(s, envelope("operation.finished", { operation_id: "op-1", state: "succeeded", result: stored }));
    expect(s.signIn?.outcome).toBeNull();
    s = run(s, { type: "sign_in_started", token: 1, operation_id: "op-1" });
    expect(s.signIn?.outcome?.kind).toBe("stored");
  });

  it("settles through a re-bootstrap's operation_settled, and a restart drops it", () => {
    const status: OperationStatus = {
      operation_id: "op-1",
      method: "config.oauth2_login",
      state: "succeeded",
      scope: "durable",
      progress: null,
      result: stored,
      error: null,
    };
    const started = run(booted(), { type: "sign_in_requested", token: 1, account: "home" }, { type: "sign_in_started", token: 1, operation_id: "op-1" });
    const settled = run(started, { type: "gui_event", event: { type: "operation_settled", operation_id: "op-1", kind: "oauth2_login", status } });
    expect(settled.signIn?.outcome?.kind).toBe("stored");
    const dropped = run(started, {
      type: "gui_event",
      event: { type: "operation_dropped", operation_id: "op-1", kind: "oauth2_login", reason: "the daemon restarted" },
    });
    expect(dropped.signIn?.outcome).toEqual({ kind: "failed", text: droppedLine("home", "the daemon restarted") });
  });

  it("a refused start ends it with the daemon's sentence and a running one cannot be closed", () => {
    let s = run(booted(), { type: "sign_in_requested", token: 1, account: "work" }, { type: "sign_in_closed" });
    expect(s.signIn?.account).toBe("work");
    s = run(s, { type: "sign_in_failed", token: 1, error: { kind: "protocol", code: -32602, message: "Account 'work' uses auth_method = \"password\"" } });
    expect(s.signIn?.outcome?.kind).toBe("failed");
    expect(s.signIn?.outcome?.text).toContain("uses auth_method");
  });
});

describe("the account wizard's candidate sign-in", () => {
  it("leaves the wizard's overlay open, and its end leaves no notice", () => {
    let s = run(booted(), { type: "open_account_wizard", preset: "graph" });
    expect(s.overlay).toBe("account_wizard");
    s = run(s, { type: "sign_in_requested", token: 1, account: "new", candidate: true }, { type: "sign_in_started", token: 1, operation_id: "op-1" });
    expect(s.overlay).toBe("account_wizard");
    expect(s.accountWizard).toEqual({ preset: "graph" });
    expect(s.signIn).toMatchObject({ account: "new", candidate: true, operation_id: "op-1" });
    s = run(s, progress("op-1"));
    expect(deviceCodeOf(s)?.code).toBe("FXTR-CODE");
    const notice = s.notice;
    s = run(s, envelope("operation.finished", { operation_id: "op-1", state: "succeeded", result: { ...stored, account: "new", staged: true } }, 902));
    expect(s.signIn?.outcome?.kind).toBe("stored");
    expect(s.notice).toBe(notice);
    s = run(s, { type: "sign_in_closed" });
    expect(s.signIn).toBeNull();
    expect(s.overlay).toBe("account_wizard");
  });

  it("a cancelled one is forgotten once it ends", () => {
    let s = run(booted(), { type: "sign_in_requested", token: 1, account: "new", candidate: true }, { type: "sign_in_cancelling" });
    s = run(s, { type: "sign_in_started", token: 1, operation_id: "op-1" });
    expect(s.signIn?.cancelling).toBe(true);
    s = run(s, envelope("operation.finished", { operation_id: "op-1", state: "cancelled", error: { code: -32008, message: "operation_cancelled" } }, 902));
    expect(s.signIn).toBeNull();
  });
});

describe("the first-run screen", () => {
  const absent: ConfigSnapshot = { revision: 0, path: "/c/config.toml", state: "absent", config: { secrets_backend: "", email: { send_hold_secs: 0 }, accounts: [] } };
  it("shows for a daemon with no account and no config.toml only", () => {
    const empty = { ...fixtures.bootstrap, snapshot: { ...fixtures.bootstrap.snapshot, accounts: [], mailboxes: {} } };
    let s = run(initialState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap: empty } });
    // No account: the connecting screen stays until the config's first read
    // says whether this is a first run, so no empty shell shows before setup.
    expect(screenFor(s)).toBe("connecting");
    s = run(s, { type: "config_loaded", gen: s.config.gen, snapshot: absent });
    expect(needsSetup(s)).toBe(true);
    expect(screenFor(s)).toBe("setup");
    s = run(s, { type: "config_loaded", gen: s.config.gen, snapshot: { ...absent, state: "ok" } });
    expect(screenFor(s)).toBe("shell");
    const withAccounts = run(booted(), { type: "config_loaded", gen: 1, snapshot: absent });
    expect(screenFor(withAccounts)).toBe("shell");
  });

  it("keeps the shell when the last account goes away mid-session, until setup is decided", () => {
    const empty = { ...fixtures.bootstrap, snapshot: { ...fixtures.bootstrap.snapshot, accounts: [], mailboxes: {} } };
    const removed = (s: AppState, revision: number) =>
      run(s, {
        type: "gui_event",
        event: {
          type: "event",
          event: {
            instance_id: fixtures.bootstrap.instance_id,
            revision,
            kind: "config.changed",
            payload: { added: [], updated: [], removed: ["home", "work"], config_revision: 1 },
          },
        },
      });
    // On the Mail view the config was never read: the window learns of the
    // removal from config.changed, or from a resync's empty bootstrap.
    for (const gone of [removed(booted(), 900), run(booted(), { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: empty } })]) {
      expect(gone.config.data).toBeNull();
      expect(screenFor(gone)).toBe("shell");
      const absentRead = run(gone, { type: "config_loaded", gen: gone.config.gen, snapshot: absent });
      expect(screenFor(absentRead)).toBe("setup");
    }
  });

  it("gives an empty shell when the config's first read fails, as before", () => {
    const empty = { ...fixtures.bootstrap, snapshot: { ...fixtures.bootstrap.snapshot, accounts: [], mailboxes: {} } };
    let s = run(initialState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap: empty } });
    s = run(s, { type: "config_failed", gen: s.config.gen, error: { kind: "setup", message: "unreadable" } });
    expect(screenFor(s)).toBe("shell");
  });
});

describe("the shell before the bootstrap", () => {
  const connected = { state: "connected", instance_id: "i", daemon_version: "0.1.0", protocol: 1, fixture: false } as const;
  const empty = { ...fixtures.bootstrap, snapshot: { ...fixtures.bootstrap.snapshot, accounts: [], mailboxes: {} } };

  it("shows once connected when the last bootstrap served an account", () => {
    const returning = initialState({ ...DEFAULT_PREFS, hadAccounts: true });
    expect(screenFor(returning)).toBe("connecting");
    expect(screenFor(run(returning, { type: "gui_event", event: { type: "connection", status: connected } }))).toBe("shell");
    expect(screenFor(run(returning, { type: "gui_event", event: { type: "connection", status: { state: "reconnecting", reason: "r", last_error: null } } }))).toBe(
      "connecting",
    );
    const first = run(initialState(), { type: "gui_event", event: { type: "connection", status: connected } });
    expect(screenFor(first)).toBe("connecting");
  });

  it("is remembered from each bootstrap", () => {
    expect(booted().prefs.hadAccounts).toBe(true);
    const s = run(booted(), { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: empty } });
    expect(s.prefs.hadAccounts).toBe(false);
    // An unchanged hint keeps the prefs object, so the store writes no localStorage.
    const b = booted();
    const again = run(b, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: fixtures.bootstrap } });
    expect(again.prefs).toBe(b.prefs);
  });
});
