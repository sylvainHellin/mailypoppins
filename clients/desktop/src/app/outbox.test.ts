import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { beforeEach, describe, expect, it } from "vitest";
import { reducer, type Action } from "@/app/reducer";
import { UNREACHED_RETRY_HOURS } from "@/app/outboxRetry";
import { cursorRow, hiddenByOutbox, outboxRows, outboxSummary, queueDepth, queueText, retryDialog, retryResult, discardDialog, retryable, stateLabel, withdrawn } from "@/app/outbox";
import { initialState, isStale, type AppState } from "@/app/state";
import { fixtures, outboxListing, mock, resetMock } from "@/test/tauri-mock";
import { GUI_ENTRIES, paletteEntries, type ActionId } from "@/keymap/catalog";
import { rowNotes } from "@/components/outbox/OutboxView";
import type { OperationStatus, OutboxListing, OutboxRow } from "@/protocol/types";
import { flatState } from "@/test/prefs";

const run = (s: AppState, ...actions: Action[]) => actions.reduce(reducer, s);

/** Every action the palette can run, once each. */
const paletteIds = (): ActionId[] => [...new Set([...paletteEntries(), ...GUI_ENTRIES].flatMap((e) => (e.id ? [e.id] : [])))];

function row(id: number, patch: Partial<OutboxRow> = {}): OutboxRow {
  return {
    id,
    state: "failed",
    partial: false,
    never_submitted: false,
    message_id: `<row-${id}@example.com>`,
    target_mailbox: "Sent",
    updated: 1_790_000_000,
    last_error: "421 4.7.0 the server closed the connection",
    rejected: [],
    outstanding: ["robin@example.com"],
    may_be_delivered: true,
    discarded: false,
    discard_keeps_version: false,
    ...patch,
  };
}

function listing(account: string, rows: OutboxRow[]): OutboxListing {
  mock.outbox[account] = { ever_used: true, rows };
  return outboxListing(account);
}

function booted(): AppState {
  return run(flatState(), {
    type: "gui_event",
    event: { type: "rebootstrapped", cause: "subscribed", bootstrap: fixtures.bootstrap },
  });
}

/** `work`'s outbox open and loaded with `rows`. */
function opened(rows: OutboxRow[]): AppState {
  const s = run(booted(), { type: "open_outbox", account: "work" });
  return run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: listing("work", rows) });
}

function invalidate(resource: string, revision = 700): Action {
  return {
    type: "gui_event",
    event: { type: "event", event: { instance_id: fixtures.bootstrap.instance_id, revision, kind: "state.invalidate", payload: { resource, scope: { query: "counts" } } } },
  };
}

function finished(operation_id: string, state: string, result: unknown, error: string | null = null): Action {
  return {
    type: "gui_event",
    event: {
      type: "event",
      event: {
        instance_id: fixtures.bootstrap.instance_id,
        revision: 800,
        kind: "operation.finished",
        payload: { operation_id, state, result, error: error ? { code: -32603, message: error } : null },
      },
    },
  };
}

const last = (s: AppState) => s.activity[s.activity.length - 1];

beforeEach(() => resetMock());

describe("the outbox Loadable", () => {
  it("is created on the first open, loads, and the view focuses the list pane", () => {
    let s = run(booted(), { type: "focus", pane: "sidebar" }, { type: "open_outbox", account: "home" });
    expect(s.outboxView).toEqual({ account: "home", cursor: null });
    expect(s.focus).toBe("list");
    expect(isStale(s.outbox.home)).toBe(true);
    s = run(s, { type: "outbox_loaded", account: "home", gen: s.outbox.home.gen, listing: outboxListing("home") });
    expect(isStale(s.outbox.home)).toBe(false);
    expect(cursorRow(s)?.id).toBe(1);
    expect(outboxSummary(s, "home")).toEqual({ queued: 1, failed: 0, partial: 0 });
  });

  it("goes stale on an invalidation of its account, and is created by one when never read", () => {
    let s = opened([row(5)]);
    s = run(s, invalidate("outbox:work"));
    expect(isStale(s.outbox.work)).toBe(true);
    expect(s.outbox.home).toBeUndefined();
    s = run(s, invalidate("outbox:home", 701));
    expect(isStale(s.outbox.home)).toBe(true);
    expect(s.outbox.home.data).toBeNull();
  });

  it("goes stale on every bootstrap, and a failed read keeps what it had", () => {
    let s = opened([row(5)]);
    s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: fixtures.bootstrap } });
    expect(isStale(s.outbox.work)).toBe(true);
    expect(s.outboxView?.account).toBe("work");
    s = run(s, { type: "outbox_failed", account: "work", gen: s.outbox.work.gen, error: { kind: "timeout", message: "slow" } });
    expect(s.outbox.work.error?.message).toBe("slow");
    expect(s.outbox.work.data?.rows).toHaveLength(1);
  });

  it("feeds the sidebar once loaded, where the bootstrap has no partial count", () => {
    let s = booted();
    expect(outboxSummary(s, "work")).toEqual({ queued: 0, failed: 0, partial: 0 });
    s = run(s, invalidate("outbox:work"));
    s = run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: listing("work", [row(5), row(6, { state: "done", partial: true })]) });
    expect(outboxSummary(s, "work")).toEqual({ queued: 0, failed: 1, partial: 1 });
  });
});

describe("the outbox view", () => {
  it("moves its cursor with the list's moves, and the mailbox intents close it", () => {
    let s = opened([row(5), row(6), row(7)]);
    s = run(s, { type: "move_selection", to: 1, relative: true });
    expect(cursorRow(s)?.id).toBe(6);
    s = run(s, { type: "move_selection", to: "last", relative: false });
    expect(cursorRow(s)?.id).toBe(7);
    s = run(s, { type: "move_selection", to: 5, relative: true });
    expect(cursorRow(s)?.id).toBe(7);
    const selection = s.selection;
    expect(run(s, { type: "clear_selection" }).outboxView).toBeNull();
    expect(run(s, { type: "close_outbox" }).outboxView).toBeNull();
    const back = run(s, { type: "select_mailbox", account: "work", slug: "inbox" });
    expect(back.outboxView).toBeNull();
    expect(back.selection).toEqual(selection);
    expect(run(s, { type: "search_local", query: "x" }).outboxView).toBeNull();
  });
});

describe("retry and discard", () => {
  it("a retry is pending until its operation ends, then says how and reads the outbox again", () => {
    let s = opened([row(5)]);
    s = run(s, { type: "outbox_action_requested", token: 1, kind: "retry", account: "work", row_id: 5 });
    expect(queueDepth(s).sending).toBe(1);
    s = run(s, { type: "outbox_retry_started", token: 1, operation_id: "op-r" });
    s = run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: s.outbox.work.data! });
    s = run(s, finished("op-r", "succeeded", { row_id: 5, state: null, completed: 1 }));
    expect(s.outboxActions).toEqual([]);
    expect(isStale(s.outbox.work)).toBe(true);
    expect(last(s)).toMatchObject({ kind: "applied", text: "Outbox row 5 sent; 1 Sent copy filed" });
  });

  it("an end that overtakes the retry's answer is held for it", () => {
    let s = opened([row(5)]);
    s = run(s, { type: "outbox_action_requested", token: 1, kind: "retry", account: "work", row_id: 5 });
    s = run(s, finished("op-r", "succeeded", { row_id: 5, state: "failed", completed: 0 }));
    expect(s.outboxEarly).toHaveLength(1);
    s = run(s, { type: "outbox_retry_started", token: 1, operation_id: "op-r" });
    expect(s.outboxEarly).toEqual([]);
    expect(last(s)).toMatchObject({ kind: "send_failed", text: "Outbox row 5 failed again; the outbox says why" });
  });

  it("a settle or a drop after a restart ends the retry", () => {
    const status = (state: string): OperationStatus =>
      ({ operation_id: "op-r", method: "send.outbox_retry", state, scope: "durable", progress: null, result: { row_id: 5, state: "done", completed: 1, deduped: 0, partial: true }, error: null }) as OperationStatus;
    let s = opened([row(5)]);
    s = run(s, { type: "outbox_action_requested", token: 1, kind: "retry", account: "work", row_id: 5 }, { type: "outbox_retry_started", token: 1, operation_id: "op-r" });
    const settled = run(s, { type: "gui_event", event: { type: "operation_settled", operation_id: "op-r", kind: "outbox_retry", status: status("succeeded") } });
    expect(last(settled)).toMatchObject({ kind: "send_partial", text: "Outbox row 5 partly delivered; the outbox names who never got it" });
    const dropped = run(s, { type: "gui_event", event: { type: "operation_dropped", operation_id: "op-r", kind: "outbox_retry", reason: "gone" } });
    expect(last(dropped)).toMatchObject({ kind: "send_failed", text: "The retry of outbox row 5 was interrupted; check the outbox" });
    const failed = run(s, finished("op-r", "failed", null, "no credential"));
    expect(last(failed).text).toBe("The retry of outbox row 5 failed: no credential");
  });

  it("a refused retry frees the row and says why", () => {
    let s = opened([row(5)]);
    s = run(s, { type: "outbox_action_requested", token: 1, kind: "retry", account: "work", row_id: 5 });
    s = run(s, { type: "outbox_action_failed", token: 1, error: { kind: "protocol", code: -32602, message: "outbox row 5 is pending_send" } });
    expect(s.outboxActions).toEqual([]);
    expect(last(s)).toMatchObject({ kind: "send_failed", text: "The retry of outbox row 5 was refused: outbox row 5 is pending_send" });
  });

  it("a discard hides the row at once and moves the cursor, and a refusal puts it back", () => {
    let s = opened([row(5), row(6), row(7, { state: "done", partial: true })]);
    s = run(s, { type: "outbox_select", row_id: 6 });
    s = run(s, { type: "outbox_action_requested", token: 2, kind: "discard", account: "work", row_id: 6 });
    expect(outboxRows(s, "work").map((r) => r.id)).toEqual([5, 7]);
    expect(cursorRow(s)?.id).toBe(7);
    expect(outboxSummary(s, "work")).toEqual({ queued: 0, failed: 1, partial: 1 });
    const refused = run(s, { type: "outbox_action_failed", token: 2, error: { kind: "not_found", message: "no outbox row 6", code: -32602 } });
    expect(outboxRows(refused, "work").map((r) => r.id)).toEqual([5, 6, 7]);
    expect(last(refused).text).toBe("The discard of outbox row 6 was refused: no outbox row 6");
    const done = run(s, { type: "outbox_discarded", token: 2, message_id: "<row-6@example.com>" });
    expect(done.outbox.work.data?.rows.map((r) => r.id)).toEqual([5, 7]);
    expect(done.outbox.work.data?.counts).toEqual({ open: 0, failed: 1, partial: 1 });
    expect(isStale(done.outbox.work)).toBe(true);
    expect(last(done)).toMatchObject({ kind: "applied", text: "Discarded outbox row 6 (<row-6@example.com>)" });
  });
});

describe("a discarded invitation row given up on", () => {
  it("counts as failed, as the daemon counts it, and its discard takes it off the count at once", () => {
    const givenUp = row(5, { state: "done", partial: false, outstanding: [], last_error: "discarded, and its copy could not be filed in Sent on the server" });
    let s = opened([givenUp, row(6)]);
    expect(s.outbox.work.data?.rows.map((r) => r.id)).toEqual([5, 6]);
    expect(outboxSummary(s, "work")).toEqual({ queued: 0, failed: 2, partial: 0 });
    s = run(s, { type: "outbox_action_requested", token: 3, kind: "discard", account: "work", row_id: 5 });
    expect(outboxSummary(s, "work")).toEqual({ queued: 0, failed: 1, partial: 0 });
    const done = run(s, { type: "outbox_discarded", token: 3, message_id: "<row-5@example.com>" });
    expect(done.outbox.work.data?.counts).toEqual({ open: 0, failed: 1, partial: 0 });
  });
});

describe("the confirmations and the words", () => {
  it("retries only what the daemon admits, and warns about a second delivery", () => {
    const failed = retryDialog("work", row(5));
    expect(failed).toMatchObject({ kind: "outbox_retry", title: "Send row 5 again?" });
    expect((failed as { warning: string }).warning).toMatch(/may already have been delivered/);
    expect(retryDialog("work", row(6, { state: "sent_pending_append" }))).toMatchObject({ title: "File the Sent copy of row 6?", warning: null });
    expect(retryDialog("work", row(7, { state: "pending_send" }))).toMatch(/row 7 is queued/);
    expect(retryDialog("work", row(8, { state: "done", partial: true }))).toMatch(/row 8 is partly delivered/);
  });

  // PERSO-330: the daemon says whether a retry may deliver the row twice (`may_be_delivered`), as `mp outbox retry` reads it.
  it("warns about a second delivery only when the daemon says the row may have been delivered", () => {
    const warningOf = (r: OutboxRow) => (retryDialog("work", r) as { warning: string | null }).warning;
    expect(warningOf(row(9, { may_be_delivered: true }))).toMatch(/may already have been delivered/);
    expect(retryDialog("work", row(10, { may_be_delivered: false }))).toMatchObject({ title: "Send row 10 again?", warning: null });
    // An older daemon sends no field: the dialog warns as it always did.
    const older: Partial<OutboxRow> = row(11);
    delete older.may_be_delivered;
    expect(warningOf(older as OutboxRow)).toMatch(/may already have been delivered/);
  });

  it("names what a discard gives up, for each state", () => {
    expect(discardDialog("work", row(5)).kind).toBe("outbox_discard");
    const warning = (r: OutboxRow) => (discardDialog("work", r) as { warning: string }).warning;
    expect(warning(row(5))).toMatch(/without a verdict, so it may already have been delivered/);
    expect(warning(row(5, { state: "pending_send", never_submitted: true }))).toMatch(/never submitted/);
    expect(warning(row(5, { state: "sent_pending_append" }))).toMatch(/delivered; discarding it gives up its copy in Sent/);
    expect(warning(row(5, { state: "done", partial: true }))).toMatch(/went to some recipients/);
    expect(warning(row(5, { state: "done", partial: false }))).toMatch(/only in this machine's Sent mailbox/);
    expect(stateLabel(row(5, { state: "done", partial: false }))).toBe("Copy only on this machine");
  });

  // PERSO-308: the daemon says which rows the user discarded already and which discards keep an invitation version.
  it("retries no discarded row, and names what a discard keeps of an invitation and of a discarded row", () => {
    const discarded = row(5, { discarded: true });
    expect(retryDialog("work", discarded)).toBe("Row 5 was discarded, so it is not sent again; discard it to remove it");
    const warning = (r: OutboxRow) => (discardDialog("work", r) as { warning: string }).warning;
    expect(warning(discarded)).toBe("It was discarded already; discarding it again removes it, and its copy stays only in this machine's Sent mailbox.");
    expect(warning(row(6, { state: "sent_pending_append", discard_keeps_version: true }))).toBe(
      "It was delivered; discarding it keeps its invitation version on the agenda, and its copy still goes to Sent.",
    );
    expect(warning(row(7, { state: "sent_pending_append" }))).toBe("It was delivered; discarding it gives up its copy in Sent.");
    // An older daemon sends neither field: the row reads as before.
    const older: Partial<OutboxRow> = row(8, { state: "sent_pending_append" });
    delete older.discarded;
    delete older.discard_keeps_version;
    expect(warning(older as OutboxRow)).toBe("It was delivered; discarding it gives up its copy in Sent.");
    expect(retryDialog("work", older as OutboxRow)).toMatchObject({ title: "File the Sent copy of row 8?" });
  });

  it("says a retry's outcome in each of the row's ends", () => {
    expect(retryResult({ row_id: 5, state: "sent_pending_append", completed: 0, deduped: 0, partial: false }).text).toBe("Outbox row 5 sent; its Sent copy is still owed");
    expect(retryResult({ row_id: 5, state: "pending_send", completed: 0, deduped: 0, partial: false }).text).toBe("Outbox row 5 is queued again; the next sync sends it");
    expect(retryResult({ row_id: 5, state: null, completed: 0, deduped: 0, partial: false }).text).toBe("Outbox row 5 sent");
    // The counts are the whole drain's, so they are worded as counts, never as this row's copy (PERSO-210).
    expect(retryResult({ row_id: 5, state: null, completed: 1, deduped: 1, partial: false }).text).toBe("Outbox row 5 sent; 1 Sent copy already on the server");
    expect(retryResult({ row_id: 5, state: null, completed: 3, deduped: 1, partial: false }).text).toBe("Outbox row 5 sent; 2 Sent copies filed, 1 already on the server");
    // A row the retry delivered to everyone is done and not partial; only a done row that kept a note is partly delivered.
    expect(retryResult({ row_id: 5, state: "done", completed: 1, deduped: 0, partial: false })).toEqual({ kind: "applied", text: "Outbox row 5 sent; 1 Sent copy filed" });
    expect(retryResult({ row_id: 5, state: "done", completed: 0, deduped: 0, partial: true }).kind).toBe("send_partial");
    // An older daemon sends no partial: its done row may be partly delivered, so it keeps that reading.
    const older = { row_id: 5, state: "done", completed: 1 } as unknown as Parameters<typeof retryResult>[0];
    expect(retryResult(older)).toEqual({ kind: "send_partial", text: "Outbox row 5 partly delivered; the outbox names who never got it" });
  });

  it("counts the queue depth from the outbox, the sends and the pending changes", () => {
    let s = booted();
    expect(queueDepth(s)).toEqual({ outbox: 1, sending: 0, changes: 0, total: 1 });
    expect(queueText(queueDepth(s))).toBe("1 waiting for the server: 1 in the outbox");
    s = run(s, { type: "send_requested", token: 1, kind: "draft", account: "work", drafts: ["d"], subject: null });
    s = run(s, { type: "mutation_apply", batch: 1, kind: "flag", targets: [{ account: "work", row_id: 1001 }], value: true });
    expect(queueText(queueDepth(s))).toBe("3 waiting for the server: 1 in the outbox, 1 sending, 1 change");
    s = run(s, { type: "rsvp_requested", token: 2, account: "work", event: "imip:1008", response: "accept", summary: "x" });
    s = run(s, { type: "invite_send_requested", token: 3, account: "work", subject: "Kick-off" });
    expect(queueText(queueDepth(s))).toBe("5 waiting for the server: 1 in the outbox, 3 sending, 1 change");
  });

  it("counts a retry of a row the listing already counts as open once, and a failed row's retry as sending", () => {
    let s = opened([row(5), row(6, { state: "sent_pending_append", last_error: null, outstanding: [] })]);
    const before = queueDepth(s);
    expect(before.sending).toBe(0);
    s = run(s, { type: "outbox_action_requested", token: 1, kind: "retry", account: "work", row_id: 6 });
    expect(queueDepth(s)).toEqual({ ...before, sending: 0, total: before.total });
    s = run(s, { type: "outbox_action_requested", token: 2, kind: "retry", account: "work", row_id: 5 });
    expect(queueDepth(s)).toEqual({ ...before, sending: 1, total: before.total + 1 });
  });
});

// PERSO-330: a send that never reached the server is sent again by the daemon's drains for a day after it was queued, then parked.
describe("a send the outbox retries on its own", () => {
  const queued = 1_790_000_000;
  const retryingRow = (id: number) =>
    row(id, {
      state: "pending_send",
      never_submitted: true,
      may_be_delivered: false,
      last_error: "not sent to robin@example.com: could not connect to smtp.example.com:587: connection refused; nothing was sent",
      retry_at: queued + 30,
      retry_until: queued + UNREACHED_RETRY_HOURS * 3600,
    });
  const stoppedRow = (id: number) => row(id, { may_be_delivered: false, retry_stopped: true });
  const stops = (s: AppState) => s.activity.filter((n) => n.kind === "send_failed");

  it("labels a row the daemon retries Retrying, which it does not let R retry, and a parked one Failed", () => {
    expect(stateLabel(retryingRow(5))).toBe("Retrying");
    expect(stateLabel(row(6, { state: "pending_send" }))).toBe("Queued");
    expect(retryDialog("work", retryingRow(5))).toMatch(/row 5 is retrying$/);
    expect(stateLabel(stoppedRow(7))).toBe("Failed");
    expect(retryDialog("work", stoppedRow(7))).toMatchObject({ title: "Send row 7 again?", warning: null });
  });

  it("says once per window that the daemon stopped retrying a row, on the read that shows it parked", () => {
    let s = opened([retryingRow(5)]);
    expect(stops(s)).toEqual([]);
    s = run(s, invalidate("outbox:work"));
    s = run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: listing("work", [stoppedRow(5), row(6)]) });
    expect(stops(s)).toHaveLength(1);
    expect(last(s)).toMatchObject({
      kind: "send_failed",
      account: "work",
      text: "Outbox row 5 stopped retrying 24 hours after it was queued without reaching the server, so nothing was sent: Retry (R) in the outbox sends it",
    });
    s = run(s, invalidate("outbox:work", 701));
    s = run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: listing("work", [stoppedRow(5), row(6)]) });
    expect(stops(s)).toHaveLength(1);
    // The same row id of another account is another row.
    s = run(s, invalidate("outbox:home", 702));
    s = run(s, { type: "outbox_loaded", account: "home", gen: s.outbox.home.gen, listing: listing("home", [stoppedRow(5)]) });
    expect(stops(s)).toHaveLength(2);
    expect(last(s)).toMatchObject({ account: "home" });
  });

  // A row the daemon parked while no window was open moves no counts once one is: the bootstrap's failed count is what reads it.
  it("reads at a bootstrap the outbox of an account whose snapshot counts a failed row, and says a stopped row once", () => {
    const failedOnWork = { ...fixtures.bootstrap, snapshot: { ...fixtures.bootstrap.snapshot, outbox: { ...fixtures.bootstrap.snapshot.outbox, work: { queued: 0, failed: 1 } } } };
    let s = run(flatState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap: failedOnWork } });
    expect(isStale(s.outbox.work)).toBe(true);
    expect(s.outbox.home).toBeUndefined();
    s = run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: listing("work", [stoppedRow(5)]) });
    expect(stops(s)).toHaveLength(1);
    s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: failedOnWork } });
    s = run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: listing("work", [stoppedRow(5)]) });
    expect(stops(s)).toHaveLength(1);
  });

  it("says once what an edit of its draft did to a row, and sends no withdrawn row again", () => {
    const note = "not sent, because its draft was edited while it waited in the outbox";
    const withdrawnRow = row(5, { may_be_delivered: false, last_error: note, draft_note: note, withdrawn: true });
    const keptRow = row(6, { state: "done", last_error: "the earlier version was sent", draft_note: "the earlier version was sent" });
    let s = opened([]);
    for (const seq of [701, 702]) {
      s = run(s, invalidate("outbox:work", seq));
      s = run(s, { type: "outbox_loaded", account: "work", gen: s.outbox.work.gen, listing: listing("work", [withdrawnRow, keptRow]) });
      expect(stops(s).map((n) => n.text)).toEqual([`Outbox row 5: ${note}`, "Outbox row 6: the earlier version was sent"]);
    }
    expect(stateLabel(withdrawnRow)).toBe("Not sent");
    expect(stateLabel(keptRow)).toBe("Sent");
    expect(retryDialog("work", withdrawnRow)).toMatch(/approve the draft and send it instead$/);
    const notes = rowNotes(withdrawnRow);
    expect(notes.filter((n) => /edited/.test(n))).toEqual([expect.stringMatching(/^Not sent, because its draft was edited/)]);
    expect(notes.join()).not.toMatch(/Still to deliver/);
  });

  it("reads a row whose earlier text some recipients have as failed, never as not sent", () => {
    const reached = row(7, { last_error: "bob@example.com: timed out", outstanding: ["bob@example.com"], draft_note: "the earlier version was sent" });
    expect(withdrawn(reached)).toBe(false);
    expect(stateLabel(reached)).toBe("Failed");
    expect(retryable(reached)).toBe(true);
    expect(retryDialog("work", reached)).toMatchObject({ kind: "outbox_retry", row_id: 7 });
    expect(rowNotes(reached)).toEqual(expect.arrayContaining(["Still to deliver to bob@example.com", "The earlier version was sent", "Last error: bob@example.com: timed out"]));
  });

  it("counts the day in the daemon's hours", () => {
    const rust = readFileSync(resolve(process.cwd(), "../../crates/mp-protocol/src/send.rs"), "utf8");
    expect(rust).toContain(`pub const UNREACHED_RETRY_HOURS: i64 = ${UNREACHED_RETRY_HOURS};`);
  });
});

describe("what the outbox view hides", () => {
  it("hides every action on the mailbox selection and none of the others", () => {
    const shut = initialState();
    const open: AppState = { ...shut, outboxView: { account: "work", cursor: null } };
    const hidden = paletteIds().filter((id) => hiddenByOutbox(open, id));
    expect(hidden.sort()).toEqual(
      [
        "approve",
        "archive",
        "attach_file",
        // `B`, on the cursor message's sender (PERSO-261).
        "block_sender",
        // `n` and `fN`, on the marked or cursor rows and the list (PERSO-315).
        "note",
        "toggle_noted_only",
        // `h` and `l`, the KEYMAP's conversation rows (ticket 0142).
        "collapse_conversation",
        "copy_link",
        "copy_selector",
        "copy_sender",
        "copy_subject",
        "delete",
        "demote",
        "edit_recipients",
        "expand_conversation",
        "fetch_hit",
        "forward",
        "mark_all",
        "mark_clear",
        "mark_range",
        "mark_toggle",
        "move",
        "open_attachment",
        "open_editor",
        "open_html",
        // Enter's action, the KEYMAP's "Read (focus the body pane)" row (PERSO-92).
        "open_message",
        "reply",
        "reply_all",
        "rsvp",
        "save_attachment",
        "send",
        "send_all",
        "toggle_flag",
        "toggle_read",
      ].sort(),
    );
    for (const id of [
      "new_draft",
      "toggle_conversation_mode",
      "focus_filter",
      "open_outbox",
      "outbox_retry",
      "outbox_discard",
      "clear_selection",
      "next_message",
      "toggle_activity",
      "activity_log",
      "open_config",
      "open_log",
    ] as const) {
      expect(hiddenByOutbox(open, id)).toBe(false);
    }
    expect(paletteIds().some((id) => hiddenByOutbox(shut, id))).toBe(false);
  });
});

