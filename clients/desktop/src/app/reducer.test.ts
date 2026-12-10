import { describe, expect, it } from "vitest";
import { actionTargets, listPatchOf, progressAction, reducer, type Action } from "@/app/reducer";
import { runAction } from "@/app/actions";
import { ACTIVITY_CAP } from "@/app/pending";
import { ACCOUNT_NOT_READY, accountExpanded, isStale, listKey, refusedWhileOpening, type AppState } from "@/app/state";
import { CLOSE_OUTBOX_FIRST } from "@/app/outbox";
import { localMinute } from "@/app/outboxRetry";
import { BACK_TO_MAIL_FIRST, hiddenByView, hiddenNotice } from "@/app/views";
import { openableHits } from "@/app/search";
import { fixtures, mailboxListing } from "@/test/tauri-mock";
import type { Bootstrap, MessageListRow } from "@/protocol/types";
import type { AccountInfo, MessageList } from "@/lib/gui-types";
import { flatState } from "@/test/prefs";

const run = (s: AppState, ...actions: Action[]) => actions.reduce(reducer, s);

function inbox(account: string, mailbox: string, idShift = 0): MessageList {
  const rows = (fixtures.messages[account][mailbox] as MessageListRow[]).map((r) => ({ ...r, id: r.id + idShift }));
  return { kind: "messages", account, mailbox, total: rows.length, rows };
}

function booted(): AppState {
  let s = run(flatState(), {
    type: "gui_event",
    event: { type: "rebootstrapped", cause: "subscribed", bootstrap: fixtures.bootstrap },
  });
  s = run(s, { type: "mailboxes_loaded", account: "work", gen: 1, listing: mailboxListing("work") });
  s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: inbox("work", "inbox") });
  return s;
}

function withoutAccount(b: Bootstrap, name: string): Bootstrap {
  const mailboxes = { ...b.snapshot.mailboxes };
  delete mailboxes[name];
  return {
    ...b,
    instance_id: "fixture-instance-2",
    snapshot: { ...b.snapshot, accounts: b.snapshot.accounts.filter((a) => a.name !== name), mailboxes },
  };
}

describe("the reducer", () => {
  it("selects the first account's inbox on the first bootstrap", () => {
    const s = booted();
    expect(s.selection).toMatchObject({ account: "work", mailbox: "inbox", message: null });
    expect(s.messages.data?.kind).toBe("messages");
  });

  it("puts the cursor on the top row of a mailbox once its list lands, as the TUI does (PERSO-94)", () => {
    let s = booted();
    s = run(s, { type: "mailboxes_loaded", account: "home", gen: 1, listing: mailboxListing("home") });
    s = run(s, { type: "select_mailbox", account: "home", slug: "newsletters", focus: "list" });
    expect(s.selection.message).toBeNull();
    expect(s.messages.data).toBeNull();
    const list = inbox("home", "newsletters");
    const top = (list as Extract<MessageList, { kind: "messages" }>).rows[0];
    s = run(s, { type: "messages_loaded", key: listKey("home", "newsletters"), gen: s.messages.gen, list });
    expect(s.selection.message).toMatchObject({ row_id: top.id, message_id: top.message_id, verified: true });
    expect(s.focus).toBe("list");
  });

  it("moves no cursor on a refetch of the same mailbox, nor after Escape cleared it before the list landed", () => {
    let s = booted();
    const rows = (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows;
    s = run(s, { type: "select_mailbox", account: "work", slug: "sent" }, { type: "select_mailbox", account: "work", slug: "inbox" });
    s = run(s, { type: "clear_selection" });
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: inbox("work", "inbox") });
    expect(s.selection.message).toBeNull();

    s = run(s, { type: "select_message", message: { row_id: rows[2].id, message_id: rows[2].message_id, selector: rows[2].selector } });
    s = { ...s, messages: { ...s.messages, gen: s.messages.gen + 1 } };
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: inbox("work", "inbox") });
    expect(s.selection.message?.message_id).toBe(rows[2].message_id);
  });

  it("restores the selection by message_id after a re-bootstrap, even when row_id moved", () => {
    let s = booted();
    const row = (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows[2];
    s = run(s, { type: "select_message", message: { row_id: row.id, message_id: row.message_id, selector: row.selector } });
    s = run(s, {
      type: "gui_event",
      event: { type: "rebootstrapped", cause: "instance_changed", bootstrap: { ...fixtures.bootstrap, instance_id: "fixture-instance-2" } },
    });
    expect(s.selection.account).toBe("work");
    expect(s.selection.mailbox).toBe("inbox");
    expect(s.selection.message?.verified).toBe(false);
    expect(isStale(s.messages)).toBe(true);

    // The daemon restarted: the same message now has another row_id.
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: inbox("work", "inbox", 500) });
    expect(s.selection.message).toMatchObject({ message_id: row.message_id, row_id: row.id + 500, verified: true });
  });

  it("opens a new-mail notification's account on its Inbox, the list focused, and an unknown account on the Mail view alone (PERSO-305)", () => {
    const s = run(booted(), { type: "focus", pane: "sidebar" });
    const opened = run(s, { type: "mail_open", account: "home" });
    expect(opened.view).toBe("mail");
    expect(opened.selection).toMatchObject({ account: "home", mailbox: "inbox" });
    expect(opened.focus).toBe("list");

    const gone = run(s, { type: "mail_open", account: "removed-since" });
    expect(gone.view).toBe("mail");
    expect(gone.selection).toMatchObject({ account: s.selection.account, mailbox: s.selection.mailbox });
  });

  it("finds an event's invitation mail on a listed twin row, whose selector carries its UID (PERSO-200)", () => {
    let s = booted();
    const rows = (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows;
    const target = rows[1];
    s = run(s, { type: "open_event_mail", account: "work", mailbox: "inbox", row_id: target.id, selector: target.selector });
    expect(s.selection.message).toMatchObject({ message_id: "", verified: false });
    // The reloaded list holds the message as a twin: same message id, two UIDs.
    const twinned = inbox("work", "inbox");
    if (twinned.kind !== "messages") throw new Error("unreachable");
    twinned.rows = twinned.rows.flatMap((r) =>
      r.id === target.id
        ? [
            { ...r, id: r.id + 1000, selector: `${r.selector}/7` },
            { ...r, selector: `${r.selector}/8` },
          ]
        : [r],
    );
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: twinned });
    expect(s.selection.message).toMatchObject({
      row_id: target.id,
      message_id: target.message_id,
      selector: `${target.selector}/8`,
      verified: true,
    });
  });

  it("clears a message the reloaded list no longer has", () => {
    let s = booted();
    const row = (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows[0];
    s = run(s, { type: "select_message", message: { row_id: row.id, message_id: row.message_id, selector: row.selector } });
    s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: fixtures.bootstrap } });
    const gone = inbox("work", "inbox");
    if (gone.kind !== "messages") throw new Error("unreachable");
    gone.rows = gone.rows.filter((r) => r.message_id !== row.message_id);
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: gone });
    expect(s.selection.message).toBeNull();
    expect(s.reader.meta).toBeNull();
  });

  it("drops a removed account and its mailboxes, falling back to the remaining one", () => {
    let s = booted();
    s = run(s, { type: "mailboxes_loaded", account: "home", gen: 1, listing: mailboxListing("home") });
    s = run(s, { type: "select_mailbox", account: "home", slug: "newsletters" });
    expect(s.selection).toMatchObject({ account: "home", mailbox: "newsletters" });
    s = run(s, {
      type: "gui_event",
      event: { type: "rebootstrapped", cause: "instance_changed", bootstrap: withoutAccount(fixtures.bootstrap, "home") },
    });
    expect(s.selection).toMatchObject({ account: "work", mailbox: "inbox", message: null });
    expect(s.mailboxes.home).toBeUndefined();
    expect(s.sidebarCursor).toEqual({ account: "work", slug: "inbox" });
  });

  it("falls back to the inbox when the selected mailbox is gone from the snapshot", () => {
    let s = booted();
    s = run(s, { type: "select_mailbox", account: "work", slug: "archive" });
    const b: Bootstrap = {
      ...fixtures.bootstrap,
      snapshot: {
        ...fixtures.bootstrap.snapshot,
        mailboxes: { ...fixtures.bootstrap.snapshot.mailboxes, work: fixtures.bootstrap.snapshot.mailboxes.work.filter((m) => m.slug !== "archive") },
      },
    };
    s = run(s, { type: "mailboxes_loaded", account: "work", gen: s.mailboxes.work.gen, listing: { ...mailboxListing("work"), mailboxes: mailboxListing("work").mailboxes.filter((m) => m.slug !== "archive") } });
    s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: b } });
    expect(s.selection).toMatchObject({ account: "work", mailbox: "inbox" });
  });

  it("marks the list and the counts stale on an invalidation of the selected mailbox", () => {
    let s = booted();
    expect(isStale(s.messages)).toBe(false);
    s = run(s, {
      type: "gui_event",
      event: {
        type: "event",
        event: { instance_id: "fixture-instance-1", revision: 101, kind: "state.invalidate", payload: { resource: "mailbox:work/inbox", scope: { query: "counts" } } },
      },
    });
    expect(isStale(s.messages)).toBe(true);
    expect(isStale(s.mailboxes.work)).toBe(true);
  });

  it("keeps an answer stale when an event lands while it was in flight", () => {
    let s = booted();
    const gen = s.messages.gen;
    s = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 101, kind: "state.invalidate", payload: { resource: "mailbox:work/inbox", scope: {} } } } });
    const inflight = s.messages.gen;
    s = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 102, kind: "state.invalidate", payload: { resource: "mailbox:work/inbox", scope: {} } } } });
    // Already stale, and the fetch asked at `inflight` may have read before this change.
    expect(s.messages.gen).toBe(inflight + 1);
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: inflight, list: inbox("work", "inbox") });
    expect(isStale(s.messages)).toBe(true);
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: inbox("work", "inbox") });
    expect(isStale(s.messages)).toBe(false);
    expect(gen).toBeLessThan(inflight);
  });

  it("shows a tick's mail when a read from before leaving the mailbox lands after coming back", () => {
    const key = listKey("work", "inbox");
    const tick = (revision: number): Action => ({
      type: "gui_event",
      event: { type: "event", event: { instance_id: "fixture-instance-1", revision, kind: "sync.completed", payload: { account: "work", severity: "ok", error: null, saved: 0 } } },
    });
    let s = run(booted(), tick(101), tick(102), tick(103));
    // A read asked now, slow to answer: it holds the inbox as it was.
    const old = { gen: s.messages.gen, lgen: s.listGen[key] ?? 0 };
    s = run(s, { type: "select_mailbox", account: "work", slug: "sent" }, { type: "select_mailbox", account: "work", slug: "inbox" });
    // Back on the inbox, a tick ingests new mail; the old read lands first.
    s = run(s, tick(104));
    s = run(s, { type: "messages_loaded", key, ...old, list: inbox("work", "inbox") });
    const fresh = inbox("work", "inbox") as Extract<MessageList, { kind: "messages" }>;
    const withNew: MessageList = { ...fresh, total: fresh.total + 1, rows: [{ ...fresh.rows[0], id: 2001, message_id: "<new@x>", selector: "mp://work/inbox/new" }, ...fresh.rows] };
    // The loader reads again while the list is stale, each read after the tick.
    for (let i = 0; i < 10 && isStale(s.messages); i++) {
      s = run(s, { type: "messages_loaded", key, gen: s.messages.gen, lgen: s.listGen[key] ?? 0, list: withNew });
    }
    expect(isStale(s.messages)).toBe(false);
    expect((s.messages.data as Extract<MessageList, { kind: "messages" }>).rows[0].id).toBe(2001);
  });

  it("ignores an event from another daemon instance", () => {
    const s = booted();
    const next = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "someone-else", revision: 900, kind: "state.invalidate", payload: { resource: "mailbox:work/inbox", scope: {} } } } });
    expect(next).toBe(s);
  });

  it("leaves everything as it was on a list.patch, a kind this client does not apply yet", () => {
    const s = booted();
    const payload = {
      account: "work",
      mailbox: "inbox",
      total: 3,
      ops: [{ op: "remove", id: 1001, ord: [1_700_000_000, 1001] }, { op: "move", id: 1002, to: "archive" }, { op: "reset" }],
    };
    const next = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 101, kind: "list.patch", payload } } });
    // The reader cache, the activity log and the list are the same objects: nothing dropped, logged or marked stale.
    expect(next).toBe(s);
    expect(next.readerCache).toBe(s.readerCache);
    expect(next.activityLog).toBe(s.activityLog);
    expect(isStale(next.messages)).toBe(false);
  });

  describe("listPatchOf, the list.patch decoder", () => {
    const patch = (ops: unknown[], extra: Record<string, unknown> = {}) => ({ account: "work", mailbox: "inbox", total: 3, ops, ...extra });

    it("keeps an op it knows and decodes one it does not as unknown, which a client applies as a reset", () => {
      const remove = { op: "remove", id: 9, ord: [1_700_000_000, 9] };
      expect(listPatchOf(patch([remove, { op: "move", id: 3, to: "archive" }, { op: "reset" }]))).toEqual(
        patch([remove, { op: "unknown" }, { op: "reset" }]),
      );
    });

    it("decodes an op of a known kind whose fields are not its own as unknown", () => {
      expect(listPatchOf(patch([{ op: "remove", id: 9, ord: 0 }, { op: "insert" }]))?.ops).toEqual([{ op: "unknown" }, { op: "unknown" }]);
    });

    it("refuses a payload without total, rather than reading a mailbox of 0 messages", () => {
      const { total: _, ...untotalled } = patch([{ op: "reset" }]);
      expect(listPatchOf(untotalled)).toBeNull();
      expect(listPatchOf(null)).toBeNull();
    });
  });

  describe("the default account from list_accounts", () => {
    const accounts = (def: string): AccountInfo[] =>
      ["work", "home"].map((name) => ({
        name,
        default: name === def,
        backend: "imap" as const,
        store_state: "ready",
        calendar_only: false,
        runtime_state: "ready" as const,
        sync_health: "ok" as const,
        outbox: { queued: 0, failed: 0 },
      }));

    it("moves the bootstrap's pick to the default account", () => {
      const reversed = { ...fixtures.bootstrap, snapshot: { ...fixtures.bootstrap.snapshot, accounts: [...fixtures.bootstrap.snapshot.accounts].reverse() } };
      let s = run(flatState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap: reversed } });
      expect(s.selection.account).toBe("home");
      expect(s.selectionAuto).toBe(true);
      s = run(s, { type: "accounts_loaded", gen: s.accounts.gen, accounts: accounts("work") });
      expect(s.selection).toMatchObject({ account: "work", mailbox: "inbox" });
    });

    it("keeps a mailbox the user chose before list_accounts answered", () => {
      let s = booted();
      expect(s.selectionAuto).toBe(true);
      s = run(s, { type: "select_mailbox", account: "home", slug: "newsletters" });
      expect(s.selectionAuto).toBe(false);
      s = run(s, { type: "accounts_loaded", gen: s.accounts.gen, accounts: accounts("work") });
      expect(s.selection).toMatchObject({ account: "home", mailbox: "newsletters" });
    });

    it("keeps a choice made between a failed list_accounts and its retry", () => {
      let s = booted();
      s = run(s, { type: "accounts_failed", gen: s.accounts.gen, error: { kind: "timeout", message: "slow" } });
      s = run(s, { type: "select_account", account: "home" });
      expect(s.selection.account).toBe("home");
      s = run(s, { type: "accounts_loaded", gen: s.accounts.gen, accounts: accounts("work") });
      expect(s.selection).toMatchObject({ account: "home", mailbox: "inbox" });
    });

    it("stays with the user's account across a later re-bootstrap", () => {
      let s = booted();
      s = run(s, { type: "select_account", account: "home" });
      s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: fixtures.bootstrap } });
      expect(s.selectionAuto).toBe(false);
      s = run(s, { type: "accounts_loaded", gen: s.accounts.gen, accounts: accounts("work") });
      expect(s.selection.account).toBe("home");
    });
  });

  it("tracks sync health and account state from events", () => {
    let s = booted();
    s = run(s, {
      type: "accounts_loaded",
      gen: s.accounts.gen,
      accounts: [{ name: "work", default: true, backend: "imap", store_state: "ready", calendar_only: false, runtime_state: "ready", sync_health: "ok", outbox: { queued: 0, failed: 0 } }],
    });
    s = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 101, kind: "sync.completed", payload: { account: "work", severity: "error", error: "login refused", saved: 0 } } } });
    expect(s.accounts.data?.[0].sync_health).toBe("failed");
    s = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 102, kind: "account.state_changed", payload: { account: "work", state: "blocked", reason: "x" } } } });
    expect(s.accounts.data?.[0].runtime_state).toBe("blocked");
  });

  it("shows an account still opening its store as opening and reads it again once ready (PERSO-109)", () => {
    let s = booted();
    s = run(s, {
      type: "accounts_loaded",
      gen: s.accounts.gen,
      accounts: [{ name: "work", default: true, backend: "imap", store_state: "opening", calendar_only: false, runtime_state: "opening", sync_health: "unknown", outbox: { queued: 0, failed: 0 } }],
    });
    const refusal = { kind: "protocol" as const, message: "work is still opening its store", code: ACCOUNT_NOT_READY };
    s = run(s, { type: "outbox_failed", account: "work", gen: s.outbox.work?.gen ?? 1, error: refusal });
    expect(refusedWhileOpening(s, "work", refusal)).toBe(true);
    expect(refusedWhileOpening(s, "work", { ...refusal, code: -32603 })).toBe(false);
    const outboxGen = s.outbox.work.gen;
    s = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 103, kind: "account.state_changed", payload: { account: "work", state: "ready" } } } });
    expect(s.accounts.data?.[0].runtime_state).toBe("ready");
    expect(refusedWhileOpening(s, "work", refusal)).toBe(false);
    expect(s.outbox.work.gen).toBe(outboxGen + 1);
  });

  it("reads the calendar again once an account that was opening is ready (PERSO-109)", () => {
    // The daemon leaves an account still opening its store out of a calendar
    // read over every account, so the view and the calendar list it answered
    // meanwhile lack that account until they are read again.
    let s = booted();
    const calendarGen = s.calendar.gen;
    const calendarsGen = s.calendars.gen;
    s = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 103, kind: "account.state_changed", payload: { account: "work", state: "ready" } } } });
    expect(s.calendar.gen).toBe(calendarGen + 1);
    expect(s.calendars.gen).toBe(calendarsGen + 1);
    s = run(s, { type: "gui_event", event: { type: "event", event: { instance_id: "fixture-instance-1", revision: 104, kind: "account.state_changed", payload: { account: "work", state: "blocked", reason: "x" } } } });
    expect(s.calendar.gen).toBe(calendarGen + 1);
  });

  it("drives the banners from disconnected, reconnected, resync and rebootstrapped", () => {
    let s = booted();
    s = run(s, { type: "gui_event", event: { type: "disconnected", reason: "socket closed" } });
    expect(s.disconnected).toBe("socket closed");
    s = run(s, { type: "gui_event", event: { type: "reconnected", instance_id: "fixture-instance-1" } });
    expect(s.disconnected).toBeNull();
    expect(s.resync).toBe("reconnected");
    s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "reconnected", bootstrap: fixtures.bootstrap } });
    expect(s.resync).toBeNull();
    s = run(s, { type: "gui_event", event: { type: "resync", instance_id: "fixture-instance-1", reason: "event_queue_overflow" } });
    expect(s.resync).toBe("event_queue_overflow");
  });

  it("cycles focus through sidebar, list and reader and walks back through history", () => {
    let s = booted();
    expect(s.focus).toBe("list");
    s = run(s, { type: "cycle_focus", dir: 1 });
    expect(s.focus).toBe("reader");
    s = run(s, { type: "cycle_focus", dir: 1 });
    expect(s.focus).toBe("sidebar");
    s = run(s, { type: "cycle_focus", dir: -1 });
    expect(s.focus).toBe("reader");
    s = run(s, { type: "back" });
    expect(s.focus).toBe("sidebar");
  });

  it("focus_reader focuses the reader from any pane, brings Mail back from a view, and cycles on from there", () => {
    let s = booted();
    const dispatch = (a: Action) => {
      s = reducer(s, a);
    };
    runAction("focus_sidebar", s, dispatch);
    expect(s.focus).toBe("sidebar");
    const seq = s.focusSeq;
    runAction("focus_reader", s, dispatch);
    expect(s.focus).toBe("reader");
    // The DOM focus follows, and Back returns to the pane it came from.
    expect(s.focusSeq).toBeGreaterThan(seq);
    expect(s.history[s.history.length - 1]).toBe("sidebar");
    runAction("focus_next", s, dispatch);
    expect(s.focus).toBe("sidebar");
    runAction("focus_prev", s, dispatch);
    expect(s.focus).toBe("reader");
    s = run(s, { type: "switch_view", view: "contacts" });
    expect(s.focus).not.toBe("reader");
    runAction("focus_reader", s, dispatch);
    expect(s).toMatchObject({ view: "mail", focus: "reader" });
  });

  it("clamps the list width preference", () => {
    const s = run(booted(), { type: "set_list_width", px: 5000 });
    expect(s.prefs.listWidth).toBe(720);
  });
});

describe("the search reducer", () => {
  const hitPayload = (operation_id: string, message_id: string | null) => ({
    operation_id,
    hit: {
      account: "work", mailbox: "Inbox", message_id, row_id: null, selector: null, from: "a@example.com", to: "",
      cc: null, reply_to: null, bcc: null, subject: message_id, date_display: "", date_sort: "",
      flags: { seen: true, answered: false, forwarded: false, flagged: false }, has_attachments: false,
      is_invite: false, body_text: "", html_body: null,
    },
  });
  const envelope = (kind: string, payload: unknown, revision: number): Action => ({
    type: "gui_event",
    event: { type: "event", event: { instance_id: "fixture-instance-1", revision, kind, payload } },
  });

  it("holds hits that overtake the start answer and replays those of its operation", () => {
    let s = run(booted(), { type: "search_server", query: "x" });
    const seq = s.search!.seq;
    s = run(s, envelope("message.server_hit", hitPayload("op-7", "<a>"), 900), envelope("message.server_hit", hitPayload("op-7", "<b>"), 901));
    expect(s.search?.hits).toHaveLength(0);
    expect(s.search?.early).toHaveLength(2);
    s = run(s, { type: "search_server_started", seq, operation_id: "op-7" });
    expect(s.search).toMatchObject({ status: "running", operationId: "op-7", early: [] });
    expect(s.search?.hits.map((h) => h.message_id)).toEqual(["<a>", "<b>"]);
  });

  it("keeps every server hit without a Message-ID, each under its own key, and none of them openable", () => {
    let s = run(booted(), { type: "search_server", query: "x" });
    s = run(s, { type: "search_server_started", seq: s.search!.seq, operation_id: "op-9" });
    s = run(
      s,
      envelope("message.server_hit", hitPayload("op-9", null), 910),
      envelope("message.server_hit", hitPayload("op-9", null), 911),
      envelope("message.server_hit", hitPayload("op-9", "<c>"), 912),
      envelope("message.server_hit", hitPayload("op-9", "<c>"), 913),
    );
    const hits = s.search!.hits;
    expect(hits.map((h) => h.message_id)).toEqual([null, null, "<c>"]);
    expect(new Set(hits.map((h) => h.key)).size).toBe(3);
    expect(openableHits(s.search!)).toEqual([]);
  });

  it("drops a start answer for a superseded run", () => {
    let s = run(booted(), { type: "search_server", query: "x" });
    const stale = s.search!.seq;
    s = run(s, { type: "search_local", query: "y" });
    s = run(s, { type: "search_server_started", seq: stale, operation_id: "op-1" });
    expect(s.search).toMatchObject({ mode: "local", operationId: null, status: "searching" });
  });

  it("runs a local search again after a daemon restart, and restores the list selection by message_id", () => {
    let s = booted();
    const row = (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows[1];
    s = run(s, { type: "select_message", message: { row_id: row.id, message_id: row.message_id, selector: row.selector } });
    s = run(s, { type: "search_local", query: "ledger" });
    const seq = s.search!.seq;
    s = run(s, { type: "search_local_loaded", seq, hits: [], order: "newest" });
    s = run(s, {
      type: "gui_event",
      event: { type: "rebootstrapped", cause: "instance_changed", bootstrap: { ...fixtures.bootstrap, instance_id: "fixture-instance-2" } },
    });
    expect(s.search).toMatchObject({ status: "searching", seq: seq + 1 });
    s = run(s, { type: "messages_loaded", key: listKey("work", "inbox"), gen: s.messages.gen, list: inbox("work", "inbox", 500) });
    expect(s.search?.restore.selection.message).toMatchObject({ row_id: row.id + 500, verified: true });
    s = run(s, { type: "exit_search" });
    expect(s.search).toBeNull();
    expect(s.selection.message).toMatchObject({ message_id: row.message_id, row_id: row.id + 500 });
  });

  it("leaves the search when another mailbox is chosen", () => {
    let s = run(booted(), { type: "search_local", query: "ledger" });
    s = run(s, { type: "jump_mailbox", index: 2 });
    expect(s.search).toBeNull();
    expect(s.selection.mailbox).toBe("sent");
  });
});

describe("mutations and pending state", () => {
  const key = listKey("work", "inbox");
  const row = (id: number) => ({ account: "work", row_id: id });
  const rows = (s: AppState) => (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows.map((r) => r.id);
  const box = (s: AppState, slug: string) => s.mailboxes.work.data!.mailboxes.find((m) => m.slug === slug)!;
  const pick = (s: AppState, id: number) => {
    const r = (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows.find((x) => x.id === id)!;
    return run(s, { type: "select_message", message: { row_id: r.id, message_id: r.message_id, selector: r.selector } });
  };
  const envelope = (kind: string, payload: unknown, revision = 500): Action => ({
    type: "gui_event",
    event: { type: "event", event: { instance_id: "fixture-instance-1", revision, kind, payload } },
  });
  const last = (s: AppState) => s.activity[s.activity.length - 1];
  const archive = (batch: number, ...ids: number[]): Action => ({ type: "mutation_apply", batch, kind: "archive", targets: ids.map(row) });

  it("archives at once, moves the counts and the cursor, and keeps the row gone once confirmed", () => {
    let s = pick(booted(), 1002);
    s = run(s, archive(1, 1002));
    expect(rows(s)).toEqual([1001, 1003, 1004, 1005, 1006, 1007, 1008]);
    expect(s.pending["work#1002"]).toMatchObject({ source: "inbox", leave: { batch: 1, kind: "archive", destination: "archive" } });
    expect(box(s, "inbox")).toMatchObject({ total: 7, unread: 3 });
    expect(box(s, "archive")).toMatchObject({ total: 4, unread: 1 });
    expect(s.selection.message?.row_id).toBe(1003);

    s = run(s, { type: "mutation_settled", batch: 1, kind: "archive", account: "work", done: [row(1002)], failed: [], moved_to: { mailbox: "archive", selector: "mp://work/archive/x" } });
    expect(s.pending).toEqual({});
    expect(rows(s)).not.toContain(1002);
    expect(box(s, "inbox").total).toBe(7);
    expect(s.activity.map((n) => [n.kind, n.text])).toEqual([["applied", "Archived 1 message"]]);
  });

  it("puts back each refused row of a batch where it was, with the daemon's reason", () => {
    let s = run(booted(), archive(1, 1002, 1003));
    s = run(s, {
      type: "mutation_settled",
      batch: 1,
      kind: "archive",
      account: "work",
      done: [row(1002)],
      failed: [{ target: row(1003), reason: "work holds no message with row id 1003" }],
    });
    expect(rows(s)).toEqual([1001, 1003, 1004, 1005, 1006, 1007, 1008]);
    expect(s.pending).toEqual({});
    expect(box(s, "inbox")).toMatchObject({ total: 7, unread: 3 });
    expect(isStale(s.mailboxes.work)).toBe(true);
    const failed = s.activity.find((n) => n.kind === "failed");
    expect(failed?.rows).toEqual([{ key: "work#1003", label: "This week in type: variable fonts", reason: "work holds no message with row id 1003" }]);
  });

  it("puts back every row of a batch whose command threw", () => {
    let s = run(booted(), archive(1, 1001, 1008));
    s = run(s, { type: "mutation_failed", batch: 1, kind: "archive", account: "work", targets: [row(1001), row(1008)], error: { kind: "timeout", message: "slow" } });
    expect(rows(s)).toEqual([1001, 1002, 1003, 1004, 1005, 1006, 1007, 1008]);
    expect(box(s, "inbox")).toMatchObject({ total: 8, unread: 4 });
    expect(last(s)?.rows.map((r) => r.reason)).toEqual(["slow", "slow"]);
  });

  it("flags in place, and a refusal puts the old flag back", () => {
    let s = run(booted(), { type: "mutation_apply", batch: 3, kind: "flag", targets: [row(1001)], value: true });
    const flagged = (x: AppState) => (x.messages.data as Extract<MessageList, { kind: "messages" }>).rows.find((r) => r.id === 1001)!.flags.flagged;
    expect(flagged(s)).toBe(true);
    s = run(s, { type: "mutation_settled", batch: 3, kind: "flag", account: "work", done: [], failed: [{ target: row(1001), reason: "no" }] });
    expect(flagged(s)).toBe(false);
  });

  it("marks read in place and moves the unread count", () => {
    const s = run(booted(), { type: "mutation_apply", batch: 4, kind: "read", targets: [row(1002), row(1001)], value: true });
    expect(box(s, "inbox").unread).toBe(3);
  });

  it("a later batch owns a row it took over: the earlier batch's answer leaves it alone", () => {
    let s = run(booted(), { type: "mutation_apply", batch: 1, kind: "flag", targets: [row(1001)], value: true });
    s = run(s, { type: "mutation_apply", batch: 2, kind: "flag", targets: [row(1001)], value: false });
    s = run(s, { type: "mutation_settled", batch: 1, kind: "flag", account: "work", done: [row(1001)], failed: [] });
    expect(s.pending["work#1001"]).toMatchObject({ flag: { batch: 2, prev: false } });
  });

  it("a refused row whose axis a newer batch of the same kind took over re-reads the list and counts", () => {
    let s = run(booted(), { type: "mutation_apply", batch: 1, kind: "flag", targets: [row(1001)], value: true });
    s = run(s, { type: "mutation_apply", batch: 2, kind: "flag", targets: [row(1001)], value: false });
    s = run(s, { type: "mutation_settled", batch: 1, kind: "flag", account: "work", done: [], failed: [{ target: row(1001), reason: "no" }] });
    expect(s.pending["work#1001"]).toMatchObject({ flag: { batch: 2 } });
    expect(isStale(s.messages)).toBe(true);
    expect(isStale(s.mailboxes.work)).toBe(true);
  });

  const flagsOf = (s: AppState, id: number) =>
    (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows.find((x) => x.id === id)!.flags;

  it("flag then read, the flag refused: the flag is put back and the read stays", () => {
    let s = run(booted(), { type: "mutation_apply", batch: 1, kind: "flag", targets: [row(1002)], value: true });
    s = run(s, { type: "mutation_apply", batch: 2, kind: "read", targets: [row(1002)], value: true });
    expect(box(s, "inbox").unread).toBe(3);
    s = run(s, { type: "mutation_settled", batch: 1, kind: "flag", account: "work", done: [], failed: [{ target: row(1002), reason: "no" }] });
    expect(flagsOf(s, 1002)).toMatchObject({ flagged: false, seen: true });
    expect(box(s, "inbox").unread).toBe(3);
    expect(s.pending["work#1002"]).toMatchObject({ flag: null, read: { batch: 2, prev: false, value: true } });
    expect(isStale(s.messages)).toBe(true);

    s = run(s, { type: "mutation_settled", batch: 2, kind: "read", account: "work", done: [row(1002)], failed: [] });
    expect(s.pending).toEqual({});
    expect(flagsOf(s, 1002)).toMatchObject({ flagged: false, seen: true });
  });

  it("read then flag, the read refused: the unread count and the read state come back, the flag stays", () => {
    let s = run(booted(), { type: "mutation_apply", batch: 1, kind: "read", targets: [row(1002)], value: true });
    s = run(s, { type: "mutation_apply", batch: 2, kind: "flag", targets: [row(1002)], value: true });
    expect(box(s, "inbox").unread).toBe(3);
    s = run(s, { type: "mutation_failed", batch: 1, kind: "read", account: "work", targets: [row(1002)], error: { kind: "timeout", message: "slow" } });
    expect(box(s, "inbox").unread).toBe(4);
    expect(flagsOf(s, 1002)).toMatchObject({ flagged: true, seen: false });
    expect(s.pending["work#1002"]).toMatchObject({ read: null, flag: { batch: 2, value: true } });
  });

  it("two archives refused in answer order re-read the list, whose order replaces the guess", () => {
    let s = run(booted(), archive(1, 1002), archive(2, 1003));
    expect(rows(s)).toEqual([1001, 1004, 1005, 1006, 1007, 1008]);
    s = run(s, { type: "mutation_settled", batch: 1, kind: "archive", account: "work", done: [], failed: [{ target: row(1002), reason: "no" }] });
    s = run(s, { type: "mutation_settled", batch: 2, kind: "archive", account: "work", done: [], failed: [{ target: row(1003), reason: "no" }] });
    // Each saved index predates the other archive: the immediate guess swaps the two.
    expect(rows(s)).toEqual([1001, 1003, 1002, 1004, 1005, 1006, 1007, 1008]);
    expect(isStale(s.messages)).toBe(true);
    s = run(s, { type: "messages_loaded", key, gen: s.messages.gen, lgen: s.listGen[key], list: inbox("work", "inbox") });
    expect(rows(s)).toEqual([1001, 1002, 1003, 1004, 1005, 1006, 1007, 1008]);
  });

  it("a list answer between the apply and the refusal re-reads the list after the restore", () => {
    let s = run(booted(), archive(1, 1003));
    // New mail lands at the top while the archive is out; the overlay keeps 1003 hidden.
    const fresh = inbox("work", "inbox") as Extract<MessageList, { kind: "messages" }>;
    const withNew: MessageList = { ...fresh, total: fresh.total + 1, rows: [{ ...fresh.rows[0], id: 1000, message_id: "<new@x>", selector: "mp://work/inbox/new" }, ...fresh.rows] };
    s = run(s, envelope("state.invalidate", { resource: "mailbox:work/inbox", scope: {} }));
    s = run(s, { type: "messages_loaded", key, gen: s.messages.gen, lgen: s.listGen[key], list: withNew });
    expect(rows(s)).toEqual([1000, 1001, 1002, 1004, 1005, 1006, 1007, 1008]);
    s = run(s, { type: "mutation_settled", batch: 1, kind: "archive", account: "work", done: [], failed: [{ target: row(1003), reason: "no" }] });
    // The saved index predates the new row: the guess lands one place too high.
    expect(rows(s)).toEqual([1000, 1001, 1003, 1002, 1004, 1005, 1006, 1007, 1008]);
    expect(isStale(s.messages)).toBe(true);
    s = run(s, { type: "messages_loaded", key, gen: s.messages.gen, lgen: s.listGen[key], list: withNew });
    expect(rows(s)).toEqual([1000, 1001, 1002, 1003, 1004, 1005, 1006, 1007, 1008]);
  });

  it("a change of another kind restores its own axis only", () => {
    let s = run(booted(), { type: "mutation_apply", batch: 1, kind: "flag", targets: [row(1002)], value: true });
    s = run(s, { type: "mutation_apply", batch: 2, kind: "read", targets: [row(1002)], value: true });
    s = run(s, { type: "mutation_failed", batch: 2, kind: "read", account: "work", targets: [row(1002)], error: { kind: "timeout", message: "slow" } });
    const r = (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows.find((x) => x.id === 1002)!;
    expect(r.flags).toMatchObject({ flagged: true, seen: false });
    expect(box(s, "inbox").unread).toBe(4);
  });

  it("restores the rolled-back account's pending rows only, and re-reads its lists", () => {
    let s = run(booted(), archive(1, 1002));
    s = run(s, { type: "mutation_apply", batch: 2, kind: "archive", targets: [{ account: "home", row_id: 1015 }] });
    s = run(s, envelope("mutations.rolled_back", { account: "work", failed: 1 }));
    expect(rows(s)).toContain(1002);
    expect(Object.keys(s.pending)).toEqual(["home#1015"]);
    expect(isStale(s.messages)).toBe(true);
    expect(last(s)).toMatchObject({ kind: "rolled_back", account: "work", text: "work: 1 mutation(s) failed and were rolled back (see the log)" });
  });

  it("drops a list reload from before the mutation, takes a newer one, and hides rows still pending", () => {
    let s = booted();
    s = run(s, envelope("state.invalidate", { resource: "mailbox:work/inbox", scope: {} }));
    const staleAt = { gen: s.messages.gen, lgen: s.listGen[key] ?? 0 };
    s = run(s, archive(1, 1002));
    expect(s.listGen[key]).toBe(staleAt.lgen + 1);

    // Requested before the archive: it still has the row, and is dropped.
    s = run(s, { type: "messages_loaded", key, ...staleAt, list: inbox("work", "inbox") });
    expect(rows(s)).not.toContain(1002);
    expect(s.messages.gen).toBe(staleAt.gen + 1);
    expect(isStale(s.messages)).toBe(true);

    // The refetch may predate the daemon's commit: the pending row stays hidden.
    s = run(s, { type: "messages_loaded", key, gen: s.messages.gen, lgen: s.listGen[key], list: inbox("work", "inbox") });
    expect(isStale(s.messages)).toBe(false);
    expect(rows(s)).not.toContain(1002);
    expect((s.messages.data as Extract<MessageList, { kind: "messages" }>).total).toBe(7);

    // Of two reloads, the older answer never replaces the newer one.
    const newer = s.messages.loadedGen;
    const before = s;
    s = run(s, { type: "messages_loaded", key, gen: newer - 1, lgen: s.listGen[key], list: inbox("work", "inbox") });
    expect(s).toBe(before);
  });

  it("clears pending and reseeds the holds on a re-bootstrap", () => {
    let s = run(booted(), archive(1, 1002));
    expect(Object.keys(s.holds)).toEqual(["fixture-hold-seed"]);
    s = run(s, envelope("send.hold_fired", { ...fixtures.bootstrap.snapshot.holds[0], remaining_secs: 0 }));
    s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: fixtures.bootstrap } });
    expect(s.pending).toEqual({});
    expect(s.holds["fixture-hold-seed"]).toMatchObject({ state: "started", remaining_secs: 60 });
  });

  describe("send holds", () => {
    const hold = { operation_id: "op-h", account: "work", draft_id: "d", subject: "Hi", hold_secs: 10, remaining_secs: 10, fires_at: "2026-09-30T12:00:10Z", origin: "tui" };

    it("follows started, tick and cancelled, and ignores a tick after the end", () => {
      let s = run(booted(), envelope("send.hold_started", hold, 501));
      expect(s.holds["op-h"]).toMatchObject({ state: "started", remaining_secs: 10 });
      s = run(s, envelope("send.hold_tick", { ...hold, remaining_secs: 7 }, 502));
      expect(s.holds["op-h"]).toMatchObject({ state: "tick", remaining_secs: 7 });
      s = run(s, envelope("send.hold_cancelled", { ...hold, remaining_secs: 0 }, 503));
      expect(s.holds["op-h"]).toMatchObject({ state: "cancelled", remaining_secs: 0 });
      s = run(s, envelope("send.hold_tick", { ...hold, remaining_secs: 6 }, 504));
      expect(s.holds["op-h"].state).toBe("cancelled");
      expect(s.activity.filter((n) => n.kind === "hold_cancelled").map((n) => n.text)).toEqual(['Send of "Hi" cancelled']);
    });

    it("follows a hold to fired, and counts the notice of a cancel once whichever lands first", () => {
      let s = run(booted(), envelope("send.hold_started", hold, 501), envelope("send.hold_fired", { ...hold, remaining_secs: 0 }, 502));
      expect(s.holds["op-h"].state).toBe("fired");
      s = run(s, { type: "hold_cancel_requested", operation_id: "fixture-hold-seed" });
      expect(s.holds["fixture-hold-seed"].cancelling).toBe(true);
      s = run(s, { type: "hold_cancel_answered", operation_id: "fixture-hold-seed", cancelled: true });
      s = run(s, envelope("send.hold_cancelled", { ...fixtures.bootstrap.snapshot.holds[0], remaining_secs: 0 }, 503));
      expect(s.holds["fixture-hold-seed"]).toMatchObject({ state: "cancelled", cancelling: false });
      expect(s.activity.filter((n) => n.kind === "hold_cancelled")).toHaveLength(1);
      s = run(s, { type: "dismiss_hold", operation_id: "op-h" });
      expect(s.holds["op-h"]).toBeUndefined();
    });

    it("reports a cancel the daemon refused", () => {
      let s = run(booted(), { type: "hold_cancel_requested", operation_id: "fixture-hold-seed" });
      s = run(s, { type: "hold_cancel_failed", operation_id: "fixture-hold-seed", error: { kind: "not_found", message: "no hold", code: -32602 } });
      expect(s.holds["fixture-hold-seed"].cancelling).toBe(false);
      expect(last(s)?.kind).toBe("hold_cancel_failed");
      s = run(s, { type: "dismiss_notice", id: last(s)!.id });
      expect(s.activity).toEqual([]);
    });
  });

  describe("the multi-select", () => {
    it("marks a range from the anchor, adds a second range, and acts in list order", () => {
      let s = booted();
      s = run(s, { type: "mark_toggle", key: "work#1002" });
      s = run(s, { type: "mark_range", key: "work#1005" });
      expect([...s.marked.keys].sort()).toEqual(["work#1002", "work#1003", "work#1004", "work#1005"]);
      expect(s.marked.anchor).toBe("work#1002");
      s = run(s, { type: "mark_range", key: "work#1001" });
      expect(s.marked.keys.size).toBe(5);
      s = run(s, { type: "mark_toggle", key: "work#1003" });
      expect(actionTargets(s)).toEqual([1001, 1002, 1004, 1005].map(row));
      s = run(s, { type: "mark_clear" });
      expect(s.marked.keys.size).toBe(0);
    });

    it("starts a range at the cursor with no anchor, and marks everything shown", () => {
      let s = pick(booted(), 1007);
      s = run(s, { type: "mark_range", key: "work#1008" });
      expect([...s.marked.keys]).toEqual(["work#1007", "work#1008"]);
      s = run(s, { type: "mark_all" });
      expect(s.marked.keys.size).toBe(8);
      expect(run(s, { type: "mark_set", keys: ["work#1001", "work#1002"], on: false }).marked.keys.size).toBe(6);
    });

    it("drops marks of rows that left, and those a reload no longer lists", () => {
      let s = run(booted(), { type: "mark_set", keys: ["work#1002", "work#1003", "work#1004"], on: true });
      s = run(s, archive(1, 1002));
      expect([...s.marked.keys]).toEqual(["work#1003", "work#1004"]);
      s = run(s, envelope("state.remove", { resource: "message:work/inbox/x" }));
      const reloaded = inbox("work", "inbox");
      if (reloaded.kind !== "messages") throw new Error("unreachable");
      reloaded.rows = reloaded.rows.filter((r) => r.id !== 1004);
      s = run(s, { type: "messages_loaded", key, gen: s.messages.gen, lgen: s.listGen[key], list: reloaded });
      expect([...s.marked.keys]).toEqual(["work#1003"]);
    });

    it("clears the marks when another mailbox is shown", () => {
      const s = run(booted(), { type: "mark_toggle", key: "work#1002" }, { type: "select_mailbox", account: "work", slug: "sent" });
      expect(s.marked.keys.size).toBe(0);
    });
  });

  describe("where the cursor goes when its row leaves", () => {
    it("goes to the next row that stays", () => {
      const s = run(pick(booted(), 1003), archive(1, 1003, 1004));
      expect(s.selection.message?.row_id).toBe(1005);
    });

    it("goes to the previous row when none follows", () => {
      const s = run(pick(booted(), 1008), archive(1, 1007, 1008));
      expect(s.selection.message?.row_id).toBe(1006);
    });

    it("goes nowhere when the list empties, and stays put when its row stays", () => {
      let s = run(pick(booted(), 1004), archive(1, 1001, 1002));
      expect(s.selection.message?.row_id).toBe(1004);
      s = run(s, archive(2, 1003, 1004, 1005, 1006, 1007, 1008));
      expect(s.selection.message).toBeNull();
      expect(s.reader.meta).toBeNull();
    });

    it("moves among search hits the same way", () => {
      let s = run(booted(), { type: "search_local", query: "x" });
      const hits = inbox("work", "inbox");
      if (hits.kind !== "messages") throw new Error("unreachable");
      s = run(s, { type: "search_local_loaded", seq: s.search!.seq, hits: hits.rows.slice(0, 3).map((r) => ({ ...r, mailbox: "inbox" })), order: "newest" });
      s = run(s, { type: "move_selection", to: 1, relative: false });
      expect(s.selection.message?.row_id).toBe(1002);
      s = run(s, archive(1, 1002));
      expect(s.search?.hits.map((h) => h.row_id)).toEqual([1001, 1003]);
      expect(s.selection.message?.row_id).toBe(1003);
    });
  });

  describe("syncs", () => {
    it("reports a failed sync, even when its end overtook the start answer", () => {
      let s = run(booted(), { type: "sync_requested" });
      s = run(s, envelope("operation.finished", { operation_id: "fixture-op-1", state: "failed", error: { code: -32000, message: "login refused" } }));
      expect(s.syncEarly).toHaveLength(1);
      s = run(s, { type: "sync_started", operation_id: "fixture-op-1", account: "home", mode: "quick" });
      expect(s.syncs).toEqual({});
      expect(last(s)).toMatchObject({ kind: "sync_failed", text: "Sync of home failed: login refused" });
    });

    it("logs a failed sync of this window once: the tick's line, and the notice without a second line", () => {
      let s = run(booted(), { type: "sync_requested" }, { type: "sync_started", operation_id: "op-1", account: "work", mode: "quick" });
      const before = s.activityLog.length;
      const tick = { account: "work", severity: "error", error: "login refused", saved: 0 };
      s = run(s, envelope("sync.completed", tick, 501));
      s = run(s, envelope("operation.finished", { operation_id: "op-1", state: "failed", error: { code: -32000, message: "login refused" } }, 502));
      expect(last(s)).toMatchObject({ kind: "sync_failed", text: "Sync of work failed: login refused" });
      expect(s.activityLog.slice(before).map((e) => e.text)).toEqual(["Fetch failed (work): login refused"]);
      // Another account's failed tick leaves this window's sync of work alone.
      s = run(s, { type: "sync_requested" }, { type: "sync_started", operation_id: "op-2", account: "work", mode: "quick" });
      s = run(s, envelope("sync.completed", { ...tick, account: "home" }, 503));
      s = run(s, envelope("operation.finished", { operation_id: "op-2", state: "failed", error: { code: -32000, message: "timeout" } }, 504));
      expect(s.activityLog.slice(-2).map((e) => e.text)).toEqual(["Fetch failed (home): login refused", "Sync of work failed: timeout"]);
    });

    it("says a sync that joined a sync already running took that sync's smaller bound", () => {
      let s = run(booted(), { type: "sync_requested" }, { type: "sync_started", operation_id: "op-1", account: "work", mode: "full" });
      s = run(s, envelope("operation.finished", { operation_id: "op-1", state: "succeeded", result: { blocked: false, outcome: null, joined: { limit: 100 } } }));
      expect(s.syncs).toEqual({});
      expect(last(s)).toMatchObject({
        kind: "sync_joined",
        text: "Joined the sync of work already running, which takes only the newest 100 messages per mailbox, fewer than this sync asked for; sync again once it is over for the rest",
      });
    });

    it("settles quietly on success and reports a dropped sync", () => {
      let s = run(booted(), { type: "sync_requested" }, { type: "sync_started", operation_id: "op-1", account: "work", mode: "full" });
      s = run(s, envelope("operation.finished", { operation_id: "op-1", state: "succeeded", result: {} }));
      expect(s.syncs).toEqual({});
      expect(s.activity).toEqual([]);
      s = run(s, { type: "sync_requested" }, { type: "sync_started", operation_id: "op-2", account: "work", mode: "quick" });
      s = run(s, { type: "gui_event", event: { type: "operation_dropped", operation_id: "op-2", kind: "sync", reason: "the daemon restarted" } });
      expect(last(s)?.text).toBe("Sync of work was dropped: the daemon restarted");
    });
  });

  describe("sends", () => {
    const hold = (remaining: number, op = "send-1") => ({
      operation_id: op,
      account: "work",
      draft_id: "angebot-antwort",
      subject: "Re: Angebot Dachsanierung",
      hold_secs: 20,
      remaining_secs: remaining,
      fires_at: "2026-09-30T12:00:20Z",
      origin: "gui",
    });
    const requested = (token = 1): Action => ({
      type: "send_requested",
      token,
      kind: "draft",
      account: "work",
      drafts: ["angebot-antwort"],
      subject: "Re: Angebot Dachsanierung",
    });
    const outcome = (delivered: boolean[]) => ({
      account: "work",
      selector: "mp://work/drafts/angebot-antwort",
      message_id: "<m@x>",
      status_line: "sent + saved",
      recipients: delivered.map((d, i) => ({
        address: `r${i}@example.com`,
        role: "To",
        delivered: d,
        error: d ? null : "550 no such mailbox",
      })),
      sent_copy: "filed",
      settle_error: null,
    });
    const finished = (state: string, extra: Record<string, unknown> = {}, op = "send-1", revision = 600) =>
      envelope("operation.finished", { operation_id: op, state, ...extra }, revision);

    it("started, ticked, fired and settled: the card counts down, then says Sent", () => {
      let s = run(booted(), requested());
      expect(s.sends).toHaveLength(1);
      // The hold's first event overtakes the command's answer.
      s = run(s, envelope("send.hold_started", hold(20), 501));
      s = run(s, { type: "send_started", token: 1, operation_id: "send-1", held: true });
      expect(s.sends[0]).toMatchObject({ operation_id: "send-1", held: true });
      s = run(s, envelope("send.hold_tick", hold(12), 502), envelope("send.hold_fired", hold(0), 503));
      expect(s.holds["send-1"].state).toBe("fired");
      expect(s.holds["send-1"].outcome).toBeUndefined();
      // Still sending until the operation settles.
      expect(s.sends).toHaveLength(1);
      s = run(s, finished("succeeded", { result: outcome([true]) }));
      expect(s.sends).toEqual([]);
      expect(s.holds["send-1"].outcome).toEqual({ tone: "sent", text: "Sent", sticky: false });
      expect(s.activity).toEqual([]);
    });

    it("started then cancelled: the card says Send cancelled and no notice repeats it", () => {
      let s = run(booted(), requested(), { type: "send_started", token: 1, operation_id: "send-1", held: true });
      s = run(s, envelope("send.hold_started", hold(20), 501), envelope("send.hold_cancelled", hold(0), 502));
      s = run(s, finished("cancelled", { error: { code: -32008, message: "operation_cancelled" } }));
      expect(s.sends).toEqual([]);
      expect(s.holds["send-1"]).toMatchObject({ state: "cancelled", outcome: { tone: "cancelled", text: "Send cancelled" } });
      expect(s.activity.filter((n) => n.kind !== "hold_cancelled")).toEqual([]);
    });

    it("settled with no hold (send_hold_secs = 0): a plain Sent notice", () => {
      let s = run(booted(), requested(), { type: "send_started", token: 1, operation_id: "send-1", held: false });
      s = run(s, finished("succeeded", { result: outcome([true, true]) }));
      expect(s.holds["send-1"]).toBeUndefined();
      expect(last(s)).toMatchObject({ kind: "applied", text: "Sent" });
    });

    it("an end that overtakes the answer is held for it", () => {
      let s = run(booted(), requested());
      s = run(s, finished("succeeded", { result: outcome([true]) }));
      expect(s.sendEarly).toHaveLength(1);
      s = run(s, { type: "send_started", token: 1, operation_id: "send-1", held: false });
      expect(s.sends).toEqual([]);
      expect(s.sendEarly).toEqual([]);
      expect(last(s)).toMatchObject({ kind: "applied", text: "Sent" });
    });

    it("a partial delivery reads Partly delivered and names the refused recipients, never a plain failure", () => {
      let s = run(booted(), requested(), { type: "send_started", token: 1, operation_id: "send-1", held: false });
      s = run(s, finished("succeeded", { result: outcome([true, false]) }));
      expect(last(s)).toMatchObject({ kind: "send_partial", text: "Partly delivered: r1@example.com (550 no such mailbox)" });
      // With a card, the card says it and stays until dismissed.
      s = run(s, requested(2), { type: "send_started", token: 2, operation_id: "send-2", held: true });
      s = run(s, envelope("send.hold_started", hold(20, "send-2"), 610), envelope("send.hold_fired", hold(0, "send-2"), 611));
      s = run(s, finished("succeeded", { result: outcome([true, false]) }, "send-2", 612));
      expect(s.holds["send-2"].outcome).toEqual({
        tone: "partial",
        text: "Partly delivered: r1@example.com (550 no such mailbox)",
        sticky: true,
      });
    });

    // PERSO-330: a send that reached no server is sent again by the daemon's drains for a day, so it is not a failure yet.
    it("a send that reached no server says it is not sent yet and until when the outbox retries it", () => {
      const until = 1_790_086_400;
      const unreached = {
        ...outcome([false]),
        status_line: "not sent yet, the outbox retries it (see `mp outbox list`)",
        recipients: [{ address: "r0@example.com", role: "To", delivered: false, error: "could not connect to smtp:587: connection refused; nothing was sent", nothing_sent: true }],
        sent_copy: "pending",
        retry_until: until,
      };
      const text = `Not sent yet: the outbox retries it on its own, until ${localMinute(until)}, 24 hours after it was queued`;
      let s = run(booted(), requested(), { type: "send_started", token: 1, operation_id: "send-1", held: false });
      s = run(s, finished("succeeded", { result: unreached }));
      expect(last(s)).toMatchObject({ kind: "send_partial", text });
      s = run(s, { type: "send_requested", token: 2, kind: "approved", account: "work", drafts: ["angebot-antwort"], subject: null });
      s = run(s, { type: "send_started", token: 2, operation_id: "send-2", held: false });
      s = run(s, finished("succeeded", { result: { account: "work", results: [unreached], sent: 0, failed: 1 } }, "send-2", 700));
      expect(last(s)).toMatchObject({ rows: [{ label: "angebot-antwort", reason: text }] });
      // Without the daemon's date it is the failure it always was.
      s = run(s, requested(3), { type: "send_started", token: 3, operation_id: "send-3", held: false });
      s = run(s, finished("succeeded", { result: { ...unreached, retry_until: undefined } }, "send-3", 800));
      expect(last(s)).toMatchObject({ kind: "send_failed", text: expect.stringMatching(/^Failed: every recipient was refused/) });
    });

    it("a failed send says Failed with the daemon's reason", () => {
      let s = run(booted(), requested(), { type: "send_started", token: 1, operation_id: "send-1", held: false });
      s = run(s, finished("failed", { error: { code: -32603, message: "421 closed" } }));
      expect(last(s)).toMatchObject({ kind: "send_failed", text: "Failed: 421 closed" });
    });

    it("a dropped send says it was interrupted and re-reads the Drafts list", () => {
      let s = run(booted(), { type: "select_mailbox", account: "work", slug: "drafts" });
      s = run(s, { type: "messages_loaded", key: listKey("work", "drafts"), gen: s.messages.gen, list: { kind: "drafts", account: "work", listing: fixtures.drafts.work } });
      expect(isStale(s.messages)).toBe(false);
      s = run(s, requested(), { type: "send_started", token: 1, operation_id: "send-1", held: true });
      s = run(s, { type: "gui_event", event: { type: "operation_dropped", operation_id: "send-1", kind: "send", reason: "the daemon restarted" } });
      expect(s.sends).toEqual([]);
      expect(last(s)).toMatchObject({ kind: "send_failed", text: "The send was interrupted; check the outbox" });
      expect(isStale(s.messages)).toBe(true);
    });

    it("a batch says Sent N, failed M with its failures as an alert", () => {
      let s = run(booted(), { type: "send_requested", token: 1, kind: "approved", account: "work", drafts: ["a", "b"], subject: null });
      s = run(s, { type: "send_started", token: 1, operation_id: "send-1", held: false });
      const result = {
        account: "work",
        results: [outcome([true]), { ...outcome([]), selector: "mp://work/drafts/b", status_line: "no recipient" }],
        sent: 1,
        failed: 1,
      };
      s = run(s, { type: "gui_event", event: { type: "operation_settled", operation_id: "send-1", kind: "send_approved", status: { operation_id: "send-1", method: "send.approved", state: "succeeded", scope: "durable", progress: null, result, error: null } } });
      expect(last(s)).toMatchObject({ kind: "send_failed", text: "Sent 1, failed 1", rows: [{ label: "b", reason: "Failed: no recipient" }] });
      s = run(s, { type: "send_requested", token: 2, kind: "approved", account: "work", drafts: [], subject: null });
      s = run(s, { type: "send_started", token: 2, operation_id: "send-2", held: false });
      s = run(s, finished("succeeded", { result: { account: "work", results: [], sent: 0, failed: 0 } }, "send-2", 700));
      expect(last(s)).toMatchObject({ kind: "applied", text: "No approved emails found" });
    });

    it("a refused start frees the draft and says why, with the file for one that does not parse", () => {
      let s = run(booted(), requested());
      const invalid = { account: "work", id: "angebot-antwort", path: "/x/angebot-antwort.md", diagnostics: [{ line: 3, message: "bad yaml" }] };
      s = run(s, { type: "send_failed", token: 1, error: { kind: "protocol", message: "bad yaml", code: -32010 }, invalid });
      expect(s.sends).toEqual([]);
      expect(last(s)).toMatchObject({ kind: "send_failed", text: "Send failed: the draft does not parse: line 3: bad yaml (/x/angebot-antwort.md)" });
    });

    it("a send outlives a re-bootstrap of the same daemon, and its ended card too", () => {
      let s = run(booted(), requested(), { type: "send_started", token: 1, operation_id: "send-1", held: true });
      s = run(s, envelope("send.hold_started", hold(20), 501), envelope("send.hold_fired", hold(0), 502));
      s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: fixtures.bootstrap } });
      expect(s.sends).toHaveLength(1);
      expect(s.holds["send-1"]?.state).toBe("fired");
      s = run(s, { type: "gui_event", event: { type: "operation_settled", operation_id: "send-1", kind: "send", status: { operation_id: "send-1", method: "send.draft", state: "succeeded", scope: "durable", progress: null, result: outcome([true]), error: null } } });
      expect(s.holds["send-1"].outcome?.text).toBe("Sent");
    });
  });

  describe("the activity notices", () => {
    const failSync = (n: number): Action => ({ type: "sync_failed", account: `acct${n}`, error: { kind: "internal", message: "no route" } });

    it("keeps the newest ACTIVITY_CAP notices, failures included, and drops the oldest", () => {
      expect(ACTIVITY_CAP).toBe(20);
      const s = run(booted(), ...Array.from({ length: 25 }, (_, i) => failSync(i + 1)));
      expect(s.activity).toHaveLength(20);
      expect(s.activity[0].account).toBe("acct6");
      expect(last(s).account).toBe("acct25");
      expect(s.activitySeq).toBe(25);
    });

    it("dismisses one notice by id, or all of them", () => {
      let s = run(booted(), failSync(1), failSync(2), failSync(3));
      s = run(s, { type: "dismiss_notice", id: s.activity[1].id });
      expect(s.activity.map((n) => n.account)).toEqual(["acct1", "acct3"]);
      s = run(s, { type: "dismiss_all_notices" });
      expect(s.activity).toEqual([]);
      expect(run(s, { type: "dismiss_all_notices" })).toBe(s);
    });
  });

  describe("operation progress", () => {
    const progressEvent = (id: string, done: number, revision: number, message: string | null = null): Action => ({
      type: "gui_event",
      event: {
        type: "event",
        event: {
          instance_id: fixtures.bootstrap.instance_id,
          revision,
          kind: "operation.progress",
          payload: { operation_id: id, phase: "contacts", done, total: null, message },
        },
      },
    });
    const finished = (id: string, revision: number): Action => ({
      type: "gui_event",
      event: {
        type: "event",
        event: { instance_id: fixtures.bootstrap.instance_id, revision, kind: "operation.finished", payload: { operation_id: id, state: "succeeded", result: {}, error: null } },
      },
    });

    it("decodes a report into the typed action and keeps the last one by operation id", () => {
      expect(progressAction({ operation_id: "op-1", phase: "device_code", done: 0, total: null, message: "https://microsoft.com/devicelogin FXTR" })).toEqual({
        type: "operation_progress",
        operation_id: "op-1",
        progress: { phase: "device_code", done: 0, total: null, message: "https://microsoft.com/devicelogin FXTR" },
      });
      expect(progressAction({ phase: "x", done: 0 })).toBeNull();
      let s = run(booted(), progressEvent("op-1", 0, 900), progressEvent("op-1", 1, 901, "work"));
      expect(s.progress).toEqual({ "op-1": { phase: "contacts", done: 1, total: null, message: "work" } });
      s = run(s, { type: "operation_progress", operation_id: "op-2", progress: { phase: "draft", done: 0, total: 2, message: null } });
      expect(Object.keys(s.progress)).toEqual(["op-1", "op-2"]);
    });

    it("drops the report when its operation finishes, settles or is dropped", () => {
      let s = run(booted(), progressEvent("op-1", 0, 900), progressEvent("op-2", 0, 901), progressEvent("op-3", 0, 902));
      s = run(s, finished("op-1", 903));
      expect(Object.keys(s.progress)).toEqual(["op-2", "op-3"]);
      s = run(s, {
        type: "gui_event",
        event: { type: "operation_settled", operation_id: "op-2", kind: "sync", status: { operation_id: "op-2", method: "sync.quick", state: "succeeded", scope: "durable", progress: null, result: null, error: null } },
      });
      s = run(s, { type: "gui_event", event: { type: "operation_dropped", operation_id: "op-3", kind: "sync", reason: "daemon restarted" } });
      expect(s.progress).toEqual({});
    });

    it("keeps the reports over a re-bootstrap of the same daemon and drops them for another", () => {
      let s = run(booted(), progressEvent("op-1", 0, 900));
      s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "resync", bootstrap: fixtures.bootstrap } });
      expect(Object.keys(s.progress)).toEqual(["op-1"]);
      s = run(s, { type: "gui_event", event: { type: "rebootstrapped", cause: "instance_changed", bootstrap: { ...fixtures.bootstrap, instance_id: "fixture-instance-2" } } });
      expect(s.progress).toEqual({});
    });
  });

  describe("views", () => {
    const view = (v: "mail" | "contacts" | "calendar" | "settings"): Action => ({ type: "switch_view", view: v });
    const rows = (s: AppState) => (s.messages.data as Extract<MessageList, { kind: "messages" }>).rows;

    it("switches to a view and back keeping the selection and the marks, with focus on the view's pane", () => {
      let s = booted();
      const row = rows(s)[1];
      s = run(s, { type: "select_message", message: { row_id: row.id, message_id: row.message_id, selector: row.selector }, focus: "reader" });
      s = run(s, { type: "mark_toggle", key: `work#${rows(s)[3].id}` });
      const seq = s.focusSeq;
      s = run(s, view("contacts"));
      expect(s.view).toBe("contacts");
      expect(s.focus).toBe("list");
      expect(s.focusSeq).toBeGreaterThan(seq);
      s = run(s, view("calendar"), view("mail"));
      expect(s.view).toBe("mail");
      expect(s.focus).toBe("list");
      expect(s.selection.message?.row_id).toBe(row.id);
      expect([...s.marked.keys]).toEqual([`work#${rows(s)[3].id}`]);
    });

    it("ends a search when it leaves Mail, and Space m inside Mail keeps it", () => {
      let s = run(booted(), { type: "search_local", query: "ledger" });
      expect(run(s, view("mail")).search?.query).toBe("ledger");
      s = run(s, view("contacts"));
      expect(s.search).toBeNull();
      expect(s.selection).toMatchObject({ account: "work", mailbox: "inbox" });
    });

    it("keeps the outbox view inside Mail across a round trip through Contacts", () => {
      let s = run(booted(), { type: "open_outbox", account: "home" }, view("contacts"));
      expect(s.outboxView?.account).toBe("home");
      s = run(s, view("mail"));
      expect(s.view).toBe("mail");
      expect(s.outboxView?.account).toBe("home");
    });

    it("hides the actions on the mailbox selection outside Mail, and names the view first", () => {
      let s = run(booted(), { type: "open_outbox", account: "work" });
      expect(hiddenNotice(s, "archive")).toBe(CLOSE_OUTBOX_FIRST);
      s = run(s, view("calendar"));
      for (const id of ["archive", "reply", "copy_selector", "mark_toggle", "open_message", "send", "open_attachment"] as const) {
        expect(hiddenByView(s, id)).toBe(true);
        expect(hiddenNotice(s, id)).toBe(BACK_TO_MAIL_FIRST);
      }
      for (const id of ["quick_sync", "cancel_hold", "toggle_help", "view_mail", "view_contacts", "open_settings", "new_draft", "dismiss_notice"] as const) {
        expect(hiddenNotice(s, id)).toBeNull();
      }
      expect(hiddenByView(run(s, view("mail"), { type: "close_outbox" }), "archive")).toBe(false);
    });

    it("comes back to Mail for a mailbox, a search, an outbox or Escape, and stays for another account", () => {
      const contacts = run(booted(), view("contacts"));
      expect(run(contacts, { type: "select_mailbox", account: "work", slug: "sent", focus: "list" }).view).toBe("mail");
      expect(run(contacts, { type: "search_local", query: "x" }).view).toBe("mail");
      expect(run(contacts, { type: "open_outbox", account: "work" }).view).toBe("mail");
      expect(run(contacts, { type: "clear_selection" })).toMatchObject({ view: "mail", focus: "list" });
      const other = run(contacts, { type: "select_account", account: "home" });
      expect(other.view).toBe("contacts");
      expect(other.selection.account).toBe("home");
    });

    it("leaves the hidden mailbox list alone for a move, and Tab skips the reader", () => {
      let s = run(booted(), view("settings"));
      expect(run(s, { type: "move_selection", to: 1, relative: true })).toBe(s);
      s = run(s, { type: "cycle_focus", dir: 1 });
      expect(s.focus).toBe("sidebar");
      s = run(s, { type: "cycle_focus", dir: 1 });
      expect(s.focus).toBe("list");
      s = run(s, { type: "cycle_focus", dir: -1 }, { type: "cycle_focus", dir: -1 });
      expect(s.focus).toBe("list");
    });

    it("never goes back into the reader of a hidden Mail", () => {
      const s = run(booted(), { type: "focus", pane: "sidebar" }, { type: "focus", pane: "reader" }, view("contacts"), { type: "back" });
      expect(s.focus).toBe("sidebar");
    });
  });
});

describe("the embedded editor's sessions", () => {
  const draft = { account: "work", draftId: "d1", path: "/fixture/work/drafts/d1.md" };
  const key = "work#draft:d1";
  const opened = () => run(booted(), { type: "compose_embedded", ...draft });
  const started = () => run(opened(), { type: "compose_started", ...draft, spawn: 1, session: 7, editor: "nvim" });
  const exited = (s: AppState, code: number | null, signal: number | null) =>
    run(s, { type: "compose_exited", account: "work", draftId: "d1", spawn: 1, code, signal });
  const firstRow = (s: AppState) => (s.messages.data?.kind === "messages" ? s.messages.data.rows : [])[0];

  it("opens a running session the reader area shows, with no PTY until the spawn answers", () => {
    const s = opened();
    expect(s.compose[key]).toMatchObject({ kind: "embedded", session: null, status: { kind: "running" }, spawn: 1 });
    expect(s.composeShown).toBe(key);
    expect(s.focus).toBe("reader");
    expect(started().compose[key]).toMatchObject({ session: 7, editor: "nvim" });
  });

  it("maps the exit: 0 ends the session and leaves its summary, a code is exited, a signal or no status crashed", () => {
    const zero = exited(started(), 0, null);
    expect(zero.compose[key]).toBeUndefined();
    expect(zero.composeShown).toBe(key);
    expect(exited(started(), 1, null).compose[key]?.status).toEqual({ kind: "exited", code: 1 });
    expect(exited(started(), null, 9).compose[key]?.status).toEqual({ kind: "crashed", code: null, signal: 9 });
    expect(exited(started(), null, null).compose[key]?.status).toEqual({ kind: "crashed", code: null, signal: null });
  });

  it("0 gives the reader's focus back to the list, a failure keeps it, and a background editor moves nothing (PERSO-124)", () => {
    expect(exited(started(), 0, null).focus).toBe("list");
    expect(exited(started(), 1, null).focus).toBe("reader");
    expect(exited(started(), null, 9).focus).toBe("reader");
    const elsewhere = run(started(), { type: "focus", pane: "sidebar" });
    expect(exited(elsewhere, 0, null).focus).toBe("sidebar");
    // In the background the reader shows something else, which keeps the focus.
    expect(exited({ ...started(), composeShown: null }, 0, null).focus).toBe("reader");
  });

  it("drops a frame of an older spawn, and Reopen spawns again on the same path", () => {
    const dead = exited(started(), 1, null);
    const again = run(dead, { type: "compose_embedded", ...draft });
    expect(again.compose[key]).toMatchObject({ spawn: 2, session: null, status: { kind: "running" }, path: draft.path });
    // The first pane's late frame names spawn 1.
    expect(exited(again, 0, null).compose[key]?.status).toEqual({ kind: "running" });
  });

  it("holds a navigation away from a running editor and replays it on either answer", () => {
    const s = started();
    const row = firstRow(s);
    const select: Action = { type: "select_message", message: { row_id: row.id, message_id: row.message_id, selector: row.selector } };
    const held = run(s, select);
    expect(held.overlay).toBe("compose_leave");
    expect(held.composeLeave).toEqual({ kind: "navigate", action: select });
    expect(held.selection.message).toBeNull();

    const kept = run(held, { type: "compose_leave_keep" });
    expect(kept.selection.message?.row_id).toBe(row.id);
    expect(kept.compose[key]?.status).toEqual({ kind: "running" });
    expect(kept.composeShown).toBeNull();
    expect(kept.overlay).toBeNull();

    const closed = run(held, { type: "compose_leave_close" });
    expect(closed.selection.message?.row_id).toBe(row.id);
    expect(closed.compose[key]).toBeUndefined();

    const stayed = run(held, { type: "overlay", overlay: null });
    expect(stayed.selection.message).toBeNull();
    expect(stayed.composeShown).toBe(key);
    expect(stayed.composeLeave).toBeNull();
  });

  it("holds a new-mail notification's click as it holds any other navigation (PERSO-305)", () => {
    const open: Action = { type: "mail_open", account: "home" };
    const held = run(started(), open);
    expect(held.overlay).toBe("compose_leave");
    expect(held.composeLeave).toEqual({ kind: "navigate", action: open });
    expect(held.selection.account).toBe("work");

    const kept = run(held, { type: "compose_leave_keep" });
    expect(kept.selection.account).toBe("home");
    expect(kept.compose[key]?.status).toEqual({ kind: "running" });
  });

  it("asks nothing when the navigation changes nothing or the editor no longer runs", () => {
    const s = started();
    expect(run(s, { type: "toggle_zoom" }).overlay).toBeNull();
    expect(run(s, { type: "focus", pane: "list" }).overlay).toBeNull();
    const dead = exited(s, 1, null);
    const row = firstRow(dead);
    const moved = run(dead, { type: "select_message", message: { row_id: row.id, message_id: row.message_id, selector: row.selector } });
    expect(moved.overlay).toBeNull();
    expect(moved.composeShown).toBeNull();
  });

  const removed = (s: AppState): AppState =>
    run(s, {
      type: "gui_event",
      event: {
        type: "event",
        event: { instance_id: fixtures.bootstrap.instance_id, revision: 5000, kind: "state.remove", payload: { resource: "draft:work/d1" } },
      },
    });

  it("a removed draft keeps a running editor, which may be fixing its frontmatter", () => {
    const s = removed(started());
    expect(s.compose[key]).toMatchObject({ kind: "embedded", session: 7, status: { kind: "running" } });
    expect(s.composeShown).toBe(key);
  });

  it("a removed draft ends an editor that already exited, and the summary of one that exited with 0", () => {
    const dead = removed(exited(started(), 1, null));
    expect(dead.compose[key]).toBeUndefined();
    expect(dead.composeShown).toBeNull();
    const summary = removed(exited(started(), 0, null));
    expect(summary.composeShown).toBeNull();
  });

  it("an external open never replaces a running embedded editor: it shows it, over a view too", () => {
    const background = { ...started(), composeShown: null };
    const calendar = run(background, { type: "switch_view", view: "calendar" });
    const s = run(calendar, { type: "compose_opening", ...draft });
    expect(s.compose[key]).toMatchObject({ kind: "embedded", session: 7, status: { kind: "running" }, spawn: 1 });
    expect(s.composeShown).toBe(key);
    expect(s.view).toBe("mail");
    expect(s.focus).toBe("reader");
    // The external launch's answers leave the embedded session alone.
    const after = run(s, { type: "compose_editing", ...draft, editor: "zed" }, { type: "compose_failed", ...draft, error: { kind: "setup", message: "x" } });
    expect(after.compose[key]).toEqual(s.compose[key]);
  });
});

describe("the embedded editor over a full-pane view", () => {
  it("opening or showing an editor brings Mail back, since the editor lives in its reader area", () => {
    const draft = { account: "work", draftId: "d1", path: "/fixture/work/drafts/d1.md" };
    const calendar = run(booted(), { type: "switch_view", view: "calendar" });
    const opened = run(calendar, { type: "compose_embedded", ...draft });
    expect(opened.view).toBe("mail");
    expect(opened.composeShown).toBe("work#draft:d1");
    const background = run(opened, { type: "switch_view", view: "contacts" });
    expect(background.overlay).toBe("compose_leave");
    const kept = run(background, { type: "compose_leave_keep" });
    expect(kept.view).toBe("contacts");
    const shown = run(kept, { type: "compose_show", account: "work", draftId: "d1" });
    expect(shown.view).toBe("mail");
    expect(shown.composeShown).toBe("work#draft:d1");
  });
});

describe("the account picker and the sidebar's collapsed accounts (ticket 0147)", () => {
  const oneAccount = (): AppState =>
    run(flatState(), {
      type: "gui_event",
      event: { type: "rebootstrapped", cause: "subscribed", bootstrap: withoutAccount(fixtures.bootstrap, "home") },
    });

  it("open_account_picker opens the overlay with two accounts and is a no-op with one", () => {
    expect(run(booted(), { type: "open_account_picker" }).overlay).toBe("account_picker");
    const one = oneAccount();
    expect(run(one, { type: "open_account_picker" })).toBe(one);
  });

  it("expands only the selected account at start, and a toggle stores an override", () => {
    const s = booted();
    expect(accountExpanded(s, "work")).toBe(true);
    expect(accountExpanded(s, "home")).toBe(false);
    const t = run(s, { type: "toggle_account_expanded", account: "home" });
    expect(t.sidebarExpanded).toEqual({ home: true });
    expect(accountExpanded(t, "home")).toBe(true);
    expect(t.selection.account).toBe("work");
  });

  it("keeps an account expanded by hand after it is selected and left, and collapses one that was not", () => {
    const there = (s: AppState) => run(s, { type: "select_account", account: "home" }, { type: "select_account", account: "work" });
    const plain = there(booted());
    expect(accountExpanded(plain, "home")).toBe(false);
    expect(accountExpanded(plain, "work")).toBe(true);
    const kept = there(run(booted(), { type: "toggle_account_expanded", account: "home" }));
    expect(accountExpanded(kept, "home")).toBe(true);
    expect(accountExpanded(kept, "work")).toBe(true);
  });

  it("opens a hand-collapsed account when it is selected", () => {
    let s = run(booted(), { type: "toggle_account_expanded", account: "home" }, { type: "toggle_account_expanded", account: "home" });
    expect(s.sidebarExpanded).toEqual({ home: false });
    s = run(s, { type: "select_account", account: "home" });
    expect(s.sidebarExpanded).toEqual({});
    expect(accountExpanded(s, "home")).toBe(true);
    expect(accountExpanded(s, "work")).toBe(false);
  });

  it("expand_account drops a hand collapse and leaves anything else alone", () => {
    const collapsed = run(booted(), { type: "toggle_account_expanded", account: "work" });
    expect(accountExpanded(collapsed, "work")).toBe(false);
    const s = run(collapsed, { type: "expand_account", account: "work" });
    expect(s.sidebarExpanded).toEqual({});
    expect(accountExpanded(s, "work")).toBe(true);
    const opened = run(booted(), { type: "toggle_account_expanded", account: "home" });
    expect(run(opened, { type: "expand_account", account: "home" })).toBe(opened);
  });

  it("walks the sidebar cursor over the expanded accounts only", () => {
    let s = run(booted(), { type: "focus", pane: "sidebar" });
    for (let i = 0; i < 10; i++) {
      s = run(s, { type: "move_sidebar_cursor", delta: 1 });
      expect(s.sidebarCursor?.account).toBe("work");
    }
    s = run(s, { type: "toggle_account_expanded", account: "home" }, { type: "move_sidebar_cursor", delta: 1 });
    expect(s.sidebarCursor).toEqual({ account: "home", slug: "inbox" });
    // Collapsing the cursor's account drops the cursor back to the selection.
    s = run(s, { type: "toggle_account_expanded", account: "home" });
    expect(s.sidebarCursor).toBeNull();
  });
});
