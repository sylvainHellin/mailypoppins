// `conversation.patch` over the held conversation list (unit F5b of the
// performance campaign): the pure fold, the reducer's gating behind the
// capability `conversation.patch.complete`, a patch during a list read, and a
// differential run against what a read of the same store answers.

import { describe, expect, it } from "vitest";
import { applyConversationPatch, CONVERSATION_PATCH_CAPABILITY, touchedThreads, type ConversationList } from "@/app/conversationPatch";
import { dateSortOf } from "@/app/listPatch";
import { conversationPatchOf, reducer, type Action } from "@/app/reducer";
import { initialState, isStale, targetKey, threadKey, type AppState } from "@/app/state";
import type { ConversationPatch, ConversationPatchOp, ConversationRow } from "@/protocol/generated";
import type { MessageListRow } from "@/protocol/types";
import { fixtures, mailboxListing, resetMock } from "@/test/tauri-mock";

const run = (s: AppState, ...actions: Action[]) => actions.reduce(reducer, s);

let revision = 7000;
function envelope(kind: string, payload: unknown): Action {
  revision += 1;
  return { type: "gui_event", event: { type: "event", event: { instance_id: fixtures.bootstrap.instance_id, revision, kind, payload } } };
}

function booted(patches: boolean): Action {
  const capabilities = fixtures.bootstrap.capabilities.filter((c) => c !== CONVERSATION_PATCH_CAPABILITY);
  const bootstrap = { ...fixtures.bootstrap, capabilities: patches ? [...capabilities, CONVERSATION_PATCH_CAPABILITY] : capabilities };
  return { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap } };
}

/** A conversation row of `work`'s Inbox as the daemon holds it: what a read lists and what a patch carries are both made from it. */
type Conv = { thread: string; id: number; secs: number; unread: number; flagged: boolean; subject: string; count: number };

const BASE = Date.UTC(2026, 8, 1) / 1000;
const conv = (thread: string, id: number, over: Partial<Conv> = {}): Conv => ({ thread, id, secs: BASE + id * 60, unread: 0, flagged: false, subject: `S${id}`, count: 1, ...over });

/** The `latest` of a conversation row, a `message.list` row. */
function latest(c: Conv): MessageListRow {
  return {
    id: c.id,
    uid: 0,
    message_id: `<m${c.id}@x>`,
    from: "Ann <ann@x>",
    to: "me@x",
    cc: null,
    reply_to: null,
    bcc: null,
    subject: c.subject,
    date_sort: dateSortOf(c.secs),
    date_display: "Tue, 1 Sep 2026",
    flags: { seen: c.unread === 0, answered: false, forwarded: false, flagged: c.flagged },
    has_attachments: false,
    is_invite: false,
    selector: `mp://work/inbox/m${c.id}@x`,
  };
}

/** The row `message.list_conversations` lists for `c`, and a patch carries. */
function row(c: Conv): ConversationRow {
  return {
    count: c.count,
    date_display: "Tue, 1 Sep 2026",
    date_sort: dateSortOf(c.secs),
    flagged: c.flagged,
    has_attachments: false,
    has_draft: false,
    latest: latest(c),
    mailboxes: ["inbox"],
    member_ids: [c.id],
    ord: [c.secs, c.id],
    participants: ["Ann <ann@x>"],
    thread_id: c.thread,
    unread: c.unread,
  };
}

/** The store: the rows each `thread_id` lists as, several for a key two unthreaded copies share. */
type Store = Map<string, Conv[]>;
const storeOf = (...cs: Conv[]): Store => {
  const st: Store = new Map();
  for (const c of cs) st.set(c.thread, [...(st.get(c.thread) ?? []), c]);
  return st;
};

/** What a read of the store answers: its rows by `ord`, descending. */
function read(store: Store): ConversationList {
  const rows = [...store.values()].flat().map(row);
  rows.sort((a, b) => (a.ord![0] !== b.ord![0] ? b.ord![0] - a.ord![0] : b.ord![1] - a.ord![1]));
  return { kind: "conversations", account: "work", mailbox: "inbox", total: rows.length, rows };
}

const patch = (ops: ConversationPatchOp[], mailbox = "inbox"): ConversationPatch => ({ account: "work", mailbox, ops });
/** The op the daemon sends for `thread` as `store` now holds it: its rows, or a remove once it lost the last. */
const opOf = (store: Store, thread: string): ConversationPatchOp => {
  const cs = store.get(thread) ?? [];
  return cs.length === 0 ? { op: "remove", thread_id: thread } : { op: "set", thread_id: thread, rows: cs.map(row) };
};

/** The window on `work`'s Inbox listed by conversation as `store` reads, the cursor on the header of `cursor`. */
function shown(store: Store, patches: boolean, cursor?: string): AppState {
  resetMock();
  let s = run(initialState(), booted(patches));
  const list = read(store);
  const gen = s.messages.gen + 1;
  s = {
    ...s,
    prefs: { ...s.prefs, flatListAccounts: [] },
    selection: { ...s.selection, account: "work", mailbox: "inbox" },
    messages: { data: list, gen, loadedGen: gen, error: null, key: "work/inbox" },
    mailboxes: { ...s.mailboxes, work: { data: mailboxListing("work"), gen: 2, loadedGen: 2, error: null } },
  };
  const at = list.rows.find((r) => r.thread_id === cursor) ?? list.rows[0];
  return at ? run(s, { type: "select_conversation", thread_id: at.thread_id, member: null }) : s;
}

const threads = (s: AppState) => (s.messages.data?.kind === "conversations" ? s.messages.data.rows.map((r) => r.thread_id) : null);
const rows = (s: AppState) => (s.messages.data as ConversationList).rows;

describe("applyConversationPatch, a patch over a held conversation list", () => {
  const store = storeOf(conv("a", 1), conv("b", 2), conv("c", 3));

  it("places each set row by its ord, drops every held row of its key, and takes the row count as the total", () => {
    const twins = storeOf(conv("a", 1), conv("b", 2), conv("b", 4), conv("c", 3));
    const r = applyConversationPatch(read(twins), patch([opOf(storeOf(conv("b", 5)), "b"), { op: "remove", thread_id: "c" }, opOf(storeOf(conv("d", 0)), "d")]));
    if (r === "reset") throw new Error("reset");
    expect(r.rows.map((x) => [x.thread_id, x.latest.id])).toEqual([
      ["b", 5],
      ["a", 1],
      ["d", 0],
    ]);
    expect(r.total).toBe(3);
  });

  it("moves a conversation whose newest member changed to its new place, ties broken by the latest id", () => {
    const r = applyConversationPatch(read(store), patch([opOf(storeOf(conv("a", 1, { secs: BASE + 3 * 60 })), "a")]));
    if (r === "reset") throw new Error("reset");
    expect(r.rows.map((x) => x.thread_id)).toEqual(["c", "a", "b"]);
  });

  it("leaves, laid twice, the list it leaves laid once", () => {
    const p = patch([opOf(storeOf(conv("a", 9)), "a"), { op: "remove", thread_id: "b" }]);
    const once = applyConversationPatch(read(store), p);
    if (once === "reset") throw new Error("reset");
    expect(applyConversationPatch(once, p)).toEqual(once);
  });

  it("answers reset for a reset, an op this build does not know, or a row without its ord", () => {
    expect(applyConversationPatch(read(store), patch([opOf(store, "a"), { op: "reset" }]))).toBe("reset");
    expect(applyConversationPatch(read(store), patch([{ op: "unknown" }]))).toBe("reset");
    const { ord: _ord, ...bare } = row(conv("a", 9));
    expect(applyConversationPatch(read(store), patch([{ op: "set", thread_id: "a", rows: [bare] }]))).toBe("reset");
  });

  it("places a row among held rows read without an ord by their date and latest id", () => {
    const held = read(store);
    const old = { ...held, rows: held.rows.map(({ ord: _ord, ...r }) => r) };
    const r = applyConversationPatch(old, patch([opOf(storeOf(conv("d", 2, { secs: BASE + 2 * 60 + 30 })), "d")]));
    if (r === "reset") throw new Error("reset");
    expect(r.rows.map((x) => x.thread_id)).toEqual(["c", "d", "b", "a"]);
  });

  it("names the conversations it touched, and decodes an op it does not know, or one missing its fields, as unknown", () => {
    expect([...touchedThreads(patch([opOf(store, "a"), { op: "remove", thread_id: "z" }, { op: "reset" }]))]).toEqual(["a", "z"]);
    const p = conversationPatchOf({ account: "work", mailbox: "inbox", ops: [{ op: "frobnicate" }, { op: "set", thread_id: "a" }, { op: "remove" }, { op: "remove", thread_id: "b" }] });
    expect(p?.ops).toEqual([{ op: "unknown" }, { op: "unknown" }, { op: "unknown" }, { op: "remove", thread_id: "b" }]);
    expect(conversationPatchOf({ account: "work", mailbox: "inbox" })).toBeNull();
  });
});

describe("conversation.patch in the reducer", () => {
  const store = storeOf(conv("a", 1), conv("b", 2, { unread: 1 }), conv("c", 3), conv("d", 4));
  /** Every change a patching daemon follows with a patch of the held list, the account's other mailboxes, drafts and notes included. */
  const covered = [
    envelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } }),
    envelope("state.invalidate", { resource: "message:work/inbox/2", scope: { query: "list" } }),
    envelope("state.invalidate", { resource: "mailbox:work/sent", scope: { query: "counts" } }),
    envelope("state.invalidate", { resource: "draft:work/offsite-note" }),
    envelope("state.remove", { resource: "message:work/inbox/77" }),
    envelope("state.remove", { resource: "message:work/archive/78" }),
    envelope("draft.changed", { account: "work", id: "offsite-note", version: "v2" }),
    envelope("note.changed", { notes: [] }),
    envelope("sync.completed", { account: "work", error: null, failed_mutations: 0 }),
  ];

  it("sets the flag from the bootstrap's capabilities, by its exact name", () => {
    expect(shown(store, true).conversationPatches).toBe(true);
    expect(shown(store, false).conversationPatches).toBe(false);
    expect(initialState().conversationPatches).toBe(false);
    const flagOf = (capabilities: string[]) =>
      run(initialState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap: { ...fixtures.bootstrap, capabilities } } }).conversationPatches;
    expect([flagOf(["conversation.patch"]), flagOf(["list.patch.complete"]), flagOf(["conversation.patch.complete"])]).toEqual([false, false, true]);
  });

  it("with the flag off, ignores a patch and reads the list again on every change, as before", () => {
    const s = shown(store, false);
    expect(run(s, envelope("conversation.patch", patch([opOf(storeOf(conv("a", 9)), "a")]))).messages).toBe(s.messages);
    for (const e of covered) expect(isStale(run(s, e).messages)).toBe(true);
  });

  it("with the flag on, reads no list on a change a patch follows, the counts as before, and the patch shows it", () => {
    const s = shown(store, true);
    for (const e of covered) {
      const next = run(s, e);
      expect(isStale(next.messages)).toBe(false);
      // The counts a conversation row cannot tell are read again as without the flag.
      expect(isStale(next.mailboxes.work!)).toBe(isStale(run(shown(store, false), e).mailboxes.work!));
    }
    const next = run(s, ...covered, envelope("conversation.patch", patch([opOf(storeOf(conv("b", 2)), "b")])));
    expect(rows(next).find((r) => r.thread_id === "b")?.unread).toBe(0);
    expect(isStale(next.messages)).toBe(false);
  });

  it("reads the list again on what no patch details: a rolled-back tick or drain, an account state change, a scope a patch says nothing of", () => {
    const s = shown(store, true);
    for (const e of [
      envelope("sync.completed", { account: "work", error: null, failed_mutations: 1 }),
      envelope("mutations.rolled_back", { account: "work", entries: [] }),
      envelope("account.state_changed", { account: "work", state: "ready" }),
      envelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "search" } }),
    ]) {
      expect(isStale(run(s, e).messages)).toBe(true);
    }
  });

  it("reads the list again on a reset, an op it does not know or a row without its ord, and drops the log", () => {
    const s = shown(store, true);
    const { ord: _ord, ...bare } = row(conv("a", 9));
    for (const ops of [[{ op: "reset" }], [{ op: "frobnicate" }], [{ op: "set", thread_id: "a", rows: [bare] }]]) {
      const next = run(s, envelope("conversation.patch", { account: "work", mailbox: "inbox", ops }));
      expect(isStale(next.messages)).toBe(true);
      expect(next.messages.data).toBe(s.messages.data);
      expect(next.listPatchLog).toBeNull();
    }
  });

  it("ignores a patch of another mailbox or of a list held flat", () => {
    const s = shown(store, true);
    expect(run(s, envelope("conversation.patch", patch([opOf(storeOf(conv("a", 9)), "a")], "archive"))).messages).toBe(s.messages);
    const flat = { ...s, prefs: { ...s.prefs, flatListAccounts: ["work"] } };
    expect(run(flat, envelope("conversation.patch", patch([opOf(storeOf(conv("a", 9)), "a")]))).messages).toBe(flat.messages);
  });

  it("keeps the cursor on its conversation across one lifted above it, follows its new latest, and drops it as a reload does once it is gone", () => {
    let s = shown(store, true, "b");
    s = run(s, envelope("conversation.patch", patch([opOf(storeOf(conv("a", 9)), "a")])));
    expect(threads(s)).toEqual(["a", "d", "c", "b"]);
    expect([s.selection.conversation?.thread_id, s.selection.message?.row_id]).toEqual(["b", 2]);
    s = run(s, envelope("conversation.patch", patch([opOf(storeOf(conv("b", 5, { secs: BASE + 60 })), "b")])));
    expect([s.selection.conversation?.thread_id, s.selection.message?.row_id]).toEqual(["b", 5]);
    s = run(s, envelope("conversation.patch", patch([{ op: "remove", thread_id: "b" }])));
    expect(threads(s)).toEqual(["a", "d", "c"]);
    expect([s.selection.conversation, s.selection.message]).toEqual([null, null]);
  });

  it("lays a change still pending over the rows it sets, which may predate its commit", () => {
    let s = shown(store, true);
    s = run(s, { type: "mutation_apply", batch: 1, kind: "flag", targets: [{ account: "work", row_id: 2 }], value: true });
    expect(rows(s).find((r) => r.thread_id === "b")?.flagged).toBe(true);
    // The daemon's row of `b`, read before the star committed, with a new subject.
    s = run(s, envelope("conversation.patch", patch([opOf(storeOf(conv("b", 2, { unread: 1, subject: "Re: S2" })), "b")])));
    const b = rows(s).find((r) => r.thread_id === "b");
    expect([b?.latest.subject, b?.flagged, b?.latest.flags.flagged]).toEqual(["Re: S2", true, true]);
  });

  it("drops the marks of the conversations it removed and keeps the others", () => {
    let s = shown(store, true);
    s = run(s, { type: "mark_set", keys: [threadKey("work", "a"), threadKey("work", "c")], on: true });
    s = run(s, envelope("conversation.patch", patch([{ op: "remove", thread_id: "a" }])));
    expect([...s.marked.keys]).toEqual([threadKey("work", "c")]);
  });

  it("keeps the anchor on an unmarked header while it drops the mark of a conversation it removed", () => {
    let s = shown(store, true);
    s = run(s, { type: "mark_set", keys: [threadKey("work", "c")], on: true });
    // Marked and unmarked again: the header holds the anchor without a mark.
    s = run(s, { type: "mark_toggle", key: threadKey("work", "a") }, { type: "mark_toggle", key: threadKey("work", "a") });
    expect([[...s.marked.keys], s.marked.anchor]).toEqual([[threadKey("work", "c")], threadKey("work", "a")]);
    s = run(s, envelope("conversation.patch", patch([{ op: "remove", thread_id: "c" }])));
    expect([[...s.marked.keys], s.marked.anchor]).toEqual([[], threadKey("work", "a")]);
  });

  it("keeps the mark of a member of an expanded conversation it did not remove", () => {
    let s = shown(storeOf(conv("a", 1), conv("b", 2, { count: 2 }), conv("c", 3)), true);
    s = run(s, { type: "conversation_expand", thread_id: "b" });
    const member = (id: number) => ({ id, mailbox: "inbox", message_id: `<m${id}@x>`, from: "Ann <ann@x>", own: false, date_display: "x", flags: { seen: true, answered: false, forwarded: false, flagged: false }, has_attachments: false, current: id === 2, selector: `mp://work/inbox/m${id}@x` });
    s = run(s, { type: "thread_loaded", key: "work/inbox", thread_id: "b", gen: s.expanded.b.gen, thread: { account: "work", thread_id: "b", subject: "S2", messages: [member(1002), member(2)] } });
    const kept = [targetKey({ account: "work", row_id: 1002 }), threadKey("work", "c")];
    s = run(s, { type: "mark_set", keys: [...kept, threadKey("work", "a")], on: true });
    s = run(s, envelope("conversation.patch", patch([{ op: "remove", thread_id: "a" }])));
    expect([...s.marked.keys].sort()).toEqual([...kept].sort());
  });

  it("reads again the expansions of the conversations it touched only, through their new latest, and drops those of removed ones", () => {
    const pairs = storeOf(conv("a", 1, { count: 2 }), conv("b", 2, { count: 2 }), conv("c", 3, { count: 2 }));
    let s = shown(pairs, true);
    for (const t of ["a", "b", "c"]) s = run(s, { type: "conversation_expand", thread_id: t });
    const settled = Object.fromEntries(Object.entries(s.expanded).map(([t, e]) => [t, { ...e, loadedGen: e.gen }]));
    s = { ...s, expanded: settled };
    s = run(s, envelope("conversation.patch", patch([opOf(storeOf(conv("a", 9, { count: 2 })), "a"), { op: "remove", thread_id: "c" }])));
    expect(isStale(s.expanded.a)).toBe(true);
    expect(s.expanded.a.row_id).toBe(9);
    expect(s.expanded.b).toBe(settled.b);
    expect(s.expanded.c).toBeUndefined();
  });

  it("drops the expansion of a conversation whose row left the list, though it did not touch it", () => {
    const pairs = storeOf(conv("a", 1, { count: 2 }), conv("b", 2, { count: 2 }), conv("c", 3, { count: 2 }));
    let s = shown(pairs, true);
    for (const t of ["a", "b"]) s = run(s, { type: "conversation_expand", thread_id: t });
    // The row of `b` left the held list while its expansion stayed.
    const left = rows(s).filter((r) => r.thread_id !== "b");
    s = { ...s, messages: { ...s.messages, data: { ...(s.messages.data as ConversationList), total: left.length, rows: left } } };
    expect(Object.keys(s.expanded).sort()).toEqual(["a", "b"]);
    s = run(s, envelope("conversation.patch", patch([opOf(storeOf(conv("c", 9, { count: 2 })), "c")])));
    expect(Object.keys(s.expanded)).toEqual(["a"]);
  });
});

describe("a conversation patch during a list read", () => {
  const before = storeOf(conv("a", 1), conv("b", 2), conv("c", 3));
  const middle = storeOf(conv("a", 1), conv("b", 2), conv("c", 3), conv("d", 4));
  const after = storeOf(conv("a", 5), conv("b", 2), conv("c", 3), conv("d", 4));
  const p1 = envelope("conversation.patch", patch([opOf(middle, "d")]));
  const p2 = envelope("conversation.patch", patch([opOf(after, "a")]));

  /** The held list gone stale for a cause no patch covers, its read in flight at `gen`. */
  function reading(): { s: AppState; gen: number; lgen: number } {
    const s = run(shown(before, true), envelope("account.state_changed", { account: "work", state: "ready" }));
    return { s, gen: s.messages.gen, lgen: s.listGen["work/inbox"] ?? 0 };
  }
  const answered = (s: AppState, gen: number, lgen: number, list: ConversationList) => run(s, { type: "messages_loaded", key: "work/inbox", gen, lgen, list });

  it("shows the patches at once and lays them again over an answer read before them", () => {
    const { s, gen, lgen } = reading();
    let next = run(s, p1, p2);
    expect(rows(next)).toEqual(read(after).rows);
    next = answered(next, gen, lgen, read(before));
    expect(rows(next)).toEqual(read(after).rows);
    expect(isStale(next.messages)).toBe(false);
  });

  it("ends equal to a fresh read when the answer was read between two patches", () => {
    const { s, gen, lgen } = reading();
    const next = answered(run(s, p1, p2), gen, lgen, read(middle));
    expect(rows(next)).toEqual(read(after).rows);
  });

  it("lays them over an answer read after them without listing a row twice, and forgets them once it landed", () => {
    const { s, gen, lgen } = reading();
    const next = answered(run(s, p1, p2), gen, lgen, read(after));
    expect(rows(next)).toEqual(read(after).rows);
    expect(next.listPatchLog?.entries ?? []).toEqual([]);
  });

  it("logs a patch while nothing is held yet and lays it over the first answer", () => {
    const { s, gen, lgen } = reading();
    const empty = { ...s, messages: { ...s.messages, data: null } };
    const next = answered(run(empty, p1), gen, lgen, read(before));
    expect(rows(next)).toEqual(read(middle).rows);
  });

  it("reads again after a reset while the read is out, rather than settle on an answer that may predate it", () => {
    const { s, gen, lgen } = reading();
    const empty = { ...s, messages: { ...s.messages, data: null } };
    for (const start of [s, empty]) {
      const next = answered(run(start, envelope("conversation.patch", patch([{ op: "reset" }]))), gen, lgen, read(before));
      expect(isStale(next.messages)).toBe(true);
    }
  });

  it("takes a row without its ord for a reset while nothing is held, as it does over a held list", () => {
    const { s, gen, lgen } = reading();
    const empty = { ...s, messages: { ...s.messages, data: null } };
    const { ord: _ord, ...bare } = row(conv("d", 4));
    const next = answered(run(empty, envelope("conversation.patch", patch([{ op: "set", thread_id: "d", rows: [bare] }]))), gen, lgen, read(before));
    expect(isStale(next.messages)).toBe(true);
    expect(next.listPatchLog).toBeNull();
  });
});

describe("the differential check", () => {
  /** A small deterministic generator, so a failure names its seed. */
  function rng(seed: number): () => number {
    let x = seed >>> 0 || 1;
    return () => {
      x ^= x << 13;
      x ^= x >>> 17;
      x ^= x << 5;
      return (x >>> 0) / 2 ** 32;
    };
  }

  for (const seed of [1, 7, 42, 1234, 99991]) {
    it(`a random run of patches, reads overlapping some, leaves the list a read gives (seed ${seed})`, () => {
      const rnd = rng(seed);
      const pick = <T>(xs: T[]): T => xs[Math.floor(rnd() * xs.length)];
      const when = () => BASE + Math.floor(rnd() * 40) * 60;
      const store: Store = new Map();
      let id = 1;
      for (; id <= 25; id++) {
        const c = conv(`t${Math.floor(rnd() * 18)}`, id, { secs: when(), unread: rnd() < 0.4 ? 1 : 0 });
        store.set(c.thread, [...(store.get(c.thread) ?? []), c]);
      }
      let s = shown(store, true);
      let out: { gen: number; lgen: number; answer: ConversationList | null } | null = null;
      for (let round = 0; round < 80; round++) {
        // A read: asked, answered by the store as it is at some later moment, landed later still.
        const roll = rnd();
        if (out === null && roll < 0.15) {
          s = run(s, envelope("account.state_changed", { account: "work", state: "ready" }));
          out = { gen: s.messages.gen, lgen: s.listGen["work/inbox"] ?? 0, answer: null };
        } else if (out !== null && out.answer === null && roll < 0.4) {
          out.answer = read(store);
        } else if (out !== null && out.answer !== null && roll < 0.4) {
          s = run(s, { type: "messages_loaded", key: "work/inbox", gen: out.gen, lgen: out.lgen, list: out.answer });
          out = null;
        }
        const touched = new Set<string>();
        const n = 1 + Math.floor(rnd() * 3);
        for (let k = 0; k < n; k++) {
          const keys = [...store.keys()];
          const r = rnd();
          if (r < 0.3 || keys.length === 0) {
            const c = conv(`t${Math.floor(rnd() * 24)}`, id++, { secs: when(), unread: rnd() < 0.5 ? 1 : 0 });
            store.set(c.thread, [...(store.get(c.thread) ?? []), c]);
            touched.add(c.thread);
          } else if (r < 0.5) {
            const t = pick(keys);
            store.delete(t);
            touched.add(t);
          } else if (r < 0.85) {
            const t = pick(keys);
            store.set(t, store.get(t)!.map((c) => ({ ...c, unread: rnd() < 0.5 ? 1 : 0, flagged: rnd() < 0.3, subject: `S${round}.${k}` })));
            touched.add(t);
          } else {
            // Re-threading: a row leaves its conversation for another.
            const from = pick(keys);
            const to = `t${Math.floor(rnd() * 24)}`;
            const [moved, ...rest] = store.get(from)!;
            if (rest.length > 0) store.set(from, rest);
            else store.delete(from);
            store.set(to, [...(store.get(to) ?? []), { ...moved, thread: to, secs: when() }]);
            touched.add(from).add(to);
          }
        }
        s = run(s, envelope("conversation.patch", patch([...touched].map((t) => opOf(store, t)))));
      }
      if (out !== null) s = run(s, { type: "messages_loaded", key: "work/inbox", gen: out.gen, lgen: out.lgen, list: out.answer ?? read(store) });
      expect(rows(s)).toEqual(read(store).rows);
      expect((s.messages.data as ConversationList).total).toBe(read(store).total);
      expect(isStale(s.messages)).toBe(false);
    });
  }
});
