import { describe, expect, it } from "vitest";
import pinned from "../../../../tests/fixtures/list_patch/list_row.pairs.json";
import { applyListPatch, dateSortOf, encodeSegment, heldRow, LIST_PATCH_CAPABILITY, ORD_UNDATED, selectorPrefix, type FlatList } from "@/app/listPatch";
import { reducer, type Action } from "@/app/reducer";
import { initialState, isStale, type AppState } from "@/app/state";
import type { MailboxListing } from "@/lib/gui-types";
import type { ListPatch, ListPatchOp, ListRow } from "@/protocol/generated";
import type { MessageListRow } from "@/protocol/types";
import { fixtures } from "@/test/tauri-mock";

const run = (s: AppState, ...actions: Action[]) => actions.reduce(reducer, s);

let revision = 5000;
function envelope(kind: string, payload: unknown): Action {
  revision += 1;
  return { type: "gui_event", event: { type: "event", event: { instance_id: fixtures.bootstrap.instance_id, revision, kind, payload } } };
}

function booted(patches: boolean): Action {
  const capabilities = fixtures.bootstrap.capabilities.filter((c) => c !== LIST_PATCH_CAPABILITY);
  const bootstrap = { ...fixtures.bootstrap, capabilities: patches ? [...capabilities, LIST_PATCH_CAPABILITY] : capabilities };
  return { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap } };
}

/** A daemon-side message of `work`'s Inbox: what a read lists and what a patch carries are both made from it. */
type Mail = { id: number; secs: number; local: string; seen: boolean; flagged: boolean; subject: string };

const BASE = Date.UTC(2026, 8, 1) / 1000;
const mail = (id: number, over: Partial<Mail> = {}): Mail => ({ id, secs: BASE + id * 60, local: `m${id}@x`, seen: true, flagged: false, subject: `S${id}`, ...over });

/** The row `message.list` gives for `m`. */
function listed(m: Mail): MessageListRow {
  return {
    id: m.id,
    uid: 0,
    message_id: `<${m.local}>`,
    from: "Ann <ann@x>",
    to: "me@x",
    cc: null,
    reply_to: null,
    bcc: null,
    subject: m.subject,
    date_sort: dateSortOf(m.secs),
    date_display: "Tue, 1 Sep 2026",
    flags: { seen: m.seen, answered: false, forwarded: false, flagged: m.flagged },
    has_attachments: false,
    is_invite: false,
    selector: `mp://work/inbox/${encodeSegment(m.local)}`,
  };
}

/** The lean row a patch gives for `m`. */
function lean(m: Mail): ListRow {
  return {
    date_display: "Tue, 1 Sep 2026",
    flags: { ...(m.seen ? { seen: true } : {}), ...(m.flagged ? { flagged: true } : {}) },
    from: "Ann <ann@x>",
    id: m.id,
    key: encodeSegment(m.local),
    ord: [m.secs, m.id],
    subject: m.subject,
    to: "me@x",
  };
}

/** What a read of the store answers: its rows newest first. */
function read(store: Map<number, Mail>): FlatList {
  const rows = [...store.values()].map(listed).sort((a, b) => (a.date_sort !== b.date_sort ? (a.date_sort < b.date_sort ? 1 : -1) : b.id - a.id));
  return { kind: "messages", account: "work", mailbox: "inbox", total: rows.length, rows };
}

const patch = (total: number, ops: ListPatchOp[]): ListPatch => ({ account: "work", mailbox: "inbox", total, ops });
const ins = (m: Mail): ListPatchOp => ({ op: "insert", row: lean(m) });
const upd = (m: Mail): ListPatchOp => ({ op: "update", row: lean(m) });
const rem = (m: Mail): ListPatchOp => ({ op: "remove", id: m.id, ord: [m.secs, m.id] });

function sidebar(store: Map<number, Mail>): MailboxListing {
  const unread = [...store.values()].filter((m) => !m.seen).length;
  const box = (slug: string, total: number, u: number) => ({ slug, label: slug, role: slug, kind: "mail", server: null, policy: "synced", total, unread: u, badge: u });
  return {
    account: "work",
    mailboxes: [box("inbox", store.size, unread), box("archive", 3, 1)],
    total: store.size + 3,
    unread: unread + 1,
    runtime_state: "ready",
    sync_health: "ok",
  } as unknown as MailboxListing;
}

/** The window on `work`'s Inbox listed flat as `store` reads, its counts too, the cursor on the row `cursor`. */
function shown(store: Map<number, Mail>, patches: boolean, cursor?: number): AppState {
  let s = run(initialState(), booted(patches));
  const list = read(store);
  const gen = s.messages.gen + 1;
  s = {
    ...s,
    prefs: { ...s.prefs, flatListAccounts: ["work"] },
    selection: { ...s.selection, account: "work", mailbox: "inbox" },
    messages: { data: list, gen, loadedGen: gen, error: null, key: "work/inbox" },
    mailboxes: { ...s.mailboxes, work: { data: sidebar(store), gen: 2, loadedGen: 2, error: null } },
  };
  const at = list.rows.find((r) => r.id === cursor) ?? list.rows[0];
  return at ? run(s, { type: "select_message", message: { row_id: at.id, message_id: at.message_id, selector: at.selector } }) : s;
}

const storeOf = (...ms: Mail[]) => new Map(ms.map((m) => [m.id, m]));
const ids = (s: AppState) => (s.messages.data?.kind === "messages" ? s.messages.data.rows.map((r) => r.id) : null);
const inbox = (s: AppState) => s.mailboxes.work?.data?.mailboxes.find((m) => m.slug === "inbox");

describe("applyListPatch, a patch over a held list", () => {
  const store = storeOf(mail(1), mail(2), mail(3));

  it("applies its ops in order, each row at its place in the order, and takes the patch's total", () => {
    const r = applyListPatch(read(store), patch(4, [ins(mail(5)), rem(mail(2)), ins(mail(0, { secs: BASE + 150 }))]));
    expect(r).not.toBe("reset");
    if (r === "reset") return;
    expect(r.list.rows.map((x) => x.id)).toEqual([5, 3, 0, 1]);
    expect(r.list.total).toBe(4);
  });

  it("treats an insert of a held row as an update, and an update or remove of a row not held as nothing", () => {
    const r = applyListPatch(read(store), patch(3, [ins(mail(2, { subject: "again" })), upd(mail(9)), rem(mail(8))]));
    if (r === "reset") throw new Error("reset");
    expect(r.list.rows.map((x) => [x.id, x.subject])).toEqual([
      [3, "S3"],
      [2, "again"],
      [1, "S1"],
    ]);
  });

  it("moves a row whose date changed to its new place", () => {
    const r = applyListPatch(read(store), patch(3, [upd(mail(1, { secs: BASE + 999 }))]));
    if (r === "reset") throw new Error("reset");
    expect(r.list.rows.map((x) => x.id)).toEqual([1, 3, 2]);
  });

  it("counts the unread it adds and takes away", () => {
    const r = applyListPatch(read(store), patch(3, [upd(mail(1, { seen: false })), ins(mail(4, { seen: false })), rem(mail(4))]));
    if (r === "reset") throw new Error("reset");
    expect(r.unread).toBe(1);
  });

  it("answers reset for a reset or an op this build does not know", () => {
    expect(applyListPatch(read(store), patch(3, [ins(mail(4)), { op: "reset" }]))).toBe("reset");
    expect(applyListPatch(read(store), patch(3, [{ op: "unknown" }]))).toBe("reset");
  });

  it("builds a held row with the selector, Message-ID and UID its key spells, and keeps an updated row's pane-only fields", () => {
    expect(selectorPrefix("a b", "Sent/2026")).toBe("mp://a%20b/Sent%2F2026/");
    const twin = heldRow({ ...lean(mail(7, { local: "x y@z" })), key: `${encodeSegment("x y@z")}/42` }, "mp://work/inbox/", undefined);
    expect([twin.selector, twin.message_id, twin.uid]).toEqual(["mp://work/inbox/x%20y@z/42", "<x y@z>", 42]);
    const held = { ...listed(mail(7)), uid: 9, cc: "c@x", message_id: "<orig@x>" };
    const kept = heldRow(lean(mail(7, { subject: "new" })), "mp://work/inbox/", held);
    expect([kept.uid, kept.cc, kept.message_id, kept.subject]).toEqual([9, "c@x", "<orig@x>", "new"]);
  });
});

describe("list.patch in the reducer", () => {
  const store = storeOf(mail(1), mail(2, { seen: false }), mail(3), mail(4));
  const counts = envelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } });

  it("sets the flag from the bootstrap's capabilities", () => {
    expect(shown(store, true).listPatches).toBe(true);
    expect(shown(store, false).listPatches).toBe(false);
    expect(initialState().listPatches).toBe(false);
  });

  it("with the flag off, ignores a patch and reads the list and the counts again on an invalidate, as before", () => {
    const s = shown(store, false);
    const next = run(s, envelope("list.patch", patch(4, [upd(mail(2))])), counts);
    expect(next.messages.data).toBe(s.messages.data);
    expect(isStale(next.messages)).toBe(true);
    expect(isStale(next.mailboxes.work!)).toBe(true);
  });

  it("with the flag on, an invalidate and a remove of the held list read nothing, and its patch shows the change and moves the counts", () => {
    const s = shown(store, true, 3);
    let next = run(s, counts, envelope("state.invalidate", { resource: "message:work/inbox/2", scope: { query: "list" } }));
    next = run(next, envelope("state.remove", { resource: "message:work/inbox/77" }));
    expect(isStale(next.messages)).toBe(false);
    expect(isStale(next.mailboxes.work!)).toBe(false);
    next = run(next, envelope("list.patch", patch(4, [upd(mail(2))])));
    expect(next.messages.data?.kind === "messages" && next.messages.data.rows.find((r) => r.id === 2)?.flags.seen).toBe(true);
    expect([inbox(next)?.unread, inbox(next)?.total, next.mailboxes.work?.data?.unread]).toEqual([0, 4, 1]);
    expect(isStale(next.messages)).toBe(false);
  });

  it("keeps the cursor on its row across a row inserted above it, and marks but those of removed rows", () => {
    let s = shown(store, true, 3);
    s = run(s, { type: "mark_set", keys: ["work#1", "work#3"], on: true });
    const next = run(s, envelope("list.patch", patch(4, [ins(mail(9)), rem(mail(1))])));
    expect(ids(next)).toEqual([9, 4, 3, 2]);
    expect(next.selection.message?.row_id).toBe(3);
    expect([...next.marked.keys]).toEqual(["work#3"]);
  });

  it("drops the selection as a reload does when the patch removes the selected row", () => {
    const s = shown(store, true, 3);
    const next = run(s, envelope("list.patch", patch(3, [rem(mail(3))])));
    expect(ids(next)).toEqual([4, 2, 1]);
    expect(next.selection.message).toBeNull();
  });

  it("reads the list and the counts again on a reset or an op it does not know", () => {
    const s = shown(store, true);
    for (const ops of [[{ op: "reset" }], [{ op: "frobnicate" }]]) {
      const next = run(s, envelope("list.patch", { account: "work", mailbox: "inbox", total: 4, ops }));
      expect(isStale(next.messages)).toBe(true);
      expect(isStale(next.mailboxes.work!)).toBe(true);
      expect(next.messages.data).toBe(s.messages.data);
    }
  });

  it("ignores a patch for a list it does not hold, and reads a conversation list again as before", () => {
    const s = shown(store, true);
    const other = run(s, envelope("list.patch", { ...patch(1, [ins(mail(9))]), mailbox: "archive" }));
    expect(other.messages).toBe(s.messages);
    const grouped = { ...s, prefs: { ...s.prefs, flatListAccounts: [] } };
    expect(run(grouped, envelope("list.patch", patch(5, [ins(mail(9))]))).messages).toBe(grouped.messages);
    expect(isStale(run(grouped, counts).messages)).toBe(true);
  });

  it("reads the list again after a sync tick that rolled a change back, and not after one that did not", () => {
    const s = shown(store, true);
    const tick = (failed: number) => envelope("sync.completed", { account: "work", error: null, failed_mutations: failed });
    expect(isStale(run(s, tick(0)).messages)).toBe(false);
    expect(isStale(run(s, tick(1)).messages)).toBe(true);
    expect(isStale(run(shown(store, false), tick(0)).messages)).toBe(true);
  });
});

describe("a patch during a list read", () => {
  const before = storeOf(mail(1), mail(2), mail(3));
  const after = storeOf(mail(1), mail(2), mail(3), mail(4));

  /** The held list gone stale for a cause no patch covers, its read in flight at `gen`. */
  function reading(): { s: AppState; gen: number; lgen: number } {
    const s = run(shown(before, true), envelope("account.state_changed", { account: "work", state: "ready" }));
    return { s, gen: s.messages.gen, lgen: s.listGen["work/inbox"] ?? 0 };
  }

  it("shows the patch at once and lays it again over an answer read before it", () => {
    const { s, gen, lgen } = reading();
    let next = run(s, envelope("list.patch", patch(4, [ins(mail(4))])));
    expect(ids(next)).toEqual([4, 3, 2, 1]);
    next = run(next, { type: "messages_loaded", key: "work/inbox", gen, lgen, list: read(before) });
    expect(ids(next)).toEqual([4, 3, 2, 1]);
    expect((next.messages.data as FlatList).total).toBe(4);
    expect(isStale(next.messages)).toBe(false);
  });

  it("lays it over an answer read after it without listing its row twice, and forgets it once that answer landed", () => {
    const { s, gen, lgen } = reading();
    let next = run(s, envelope("list.patch", patch(4, [ins(mail(4))])));
    next = run(next, { type: "messages_loaded", key: "work/inbox", gen, lgen, list: read(after) });
    expect(ids(next)).toEqual([4, 3, 2, 1]);
    expect(next.listPatchLog?.entries ?? []).toEqual([]);
  });

  it("moves the counts once, not again on the replay", () => {
    const { s, gen, lgen } = reading();
    let next = run(s, envelope("list.patch", patch(3, [upd(mail(2, { seen: false }))])));
    expect(inbox(next)?.unread).toBe(1);
    next = run(next, { type: "messages_loaded", key: "work/inbox", gen, lgen, list: read(before) });
    expect(inbox(next)?.unread).toBe(1);
    expect(next.messages.data?.kind === "messages" && next.messages.data.rows.find((r) => r.id === 2)?.flags.seen).toBe(false);
  });

  // The answer of the read out may predate the reset: it is not settled on.
  it.each([
    ["a reset", { op: "reset" }],
    ["an op this build does not know", { op: "frobnicate" }],
  ])("reads again after %s that arrived with nothing held", (_, op) => {
    const { s, gen, lgen } = reading();
    const empty = { ...s, messages: { ...s.messages, data: null } };
    const next = run(
      empty,
      envelope("list.patch", { account: "work", mailbox: "inbox", total: 3, ops: [op] }),
      { type: "messages_loaded", key: "work/inbox", gen, lgen, list: read(before) },
    );
    expect(isStale(next.messages)).toBe(true);
    expect(next.listPatchLog).toBeNull();
  });
});

describe("rows pinned against the daemon's", () => {
  // `message.list` rows beside the patch rows of the same stored messages,
  // written by the daemon test `list_row_pairs_fixture_is_what_the_daemon_answers`.
  const { account, mailbox, pairs } = pinned as unknown as { account: string; mailbox: string; pairs: { list: MessageListRow; patch: ListRow }[] };
  const prefix = selectorPrefix(account, mailbox);
  const undated = (p: { patch: ListRow }) => p.patch.ord[0] === ORD_UNDATED;
  const flat = (rows: MessageListRow[]): FlatList => ({ kind: "messages", account, mailbox, total: rows.length, rows });

  it("builds from a patch row the row the listing gives, but for the UID of a row without a twin and a Message-ID stored unbracketed", () => {
    for (const { list, patch: row } of pairs) {
      const bare = list.message_id.trim().replace(/^<+/, "").replace(/>+$/, "");
      const twin = row.key.includes("/");
      expect(heldRow(row, prefix, undefined)).toEqual({ ...list, uid: twin ? list.uid : 0, message_id: `<${bare}>` });
      expect(heldRow(row, prefix, list)).toEqual(list);
    }
  });

  it("puts an inserted row where the listing lists it", () => {
    const dated = pairs.filter((p) => !undated(p)).map((p) => p.list);
    for (const { list, patch: row } of pairs.filter((p) => !undated(p))) {
      const r = applyListPatch(flat(dated.filter((x) => x.id !== list.id)), patch(0, [{ op: "insert", row }]));
      if (r === "reset") throw new Error("reset");
      expect(r.list.rows.map((x) => x.id)).toEqual(dated.map((x) => x.id));
    }
    const ops: ListPatchOp[] = pairs.filter(undated).map((p) => ({ op: "insert", row: p.patch }));
    const r = applyListPatch(flat(dated), patch(0, ops));
    if (r === "reset") throw new Error("reset");
    expect(r.list.rows.map((x) => x.id)).toEqual(pairs.map((p) => p.list.id));
  });
});

describe("what a patch leaves to a read", () => {
  const store = storeOf(mail(1), mail(2, { seen: false }), mail(3), mail(4));

  it("patches only for a daemon that names the capability list.patch.complete", () => {
    const flagOf = (extra: string[]) => {
      const capabilities = [...fixtures.bootstrap.capabilities.filter((c) => !c.startsWith("list.patch")), ...extra];
      return run(initialState(), { type: "gui_event", event: { type: "rebootstrapped", cause: "subscribed", bootstrap: { ...fixtures.bootstrap, capabilities } } }).listPatches;
    };
    expect([flagOf(["list.patch"]), flagOf(["list.patch.complete"])]).toEqual([false, true]);
  });

  it("reads the list again on an invalidate of the held mailbox with a scope a patch says nothing of", () => {
    const s = shown(store, true);
    const next = run(s, envelope("state.invalidate", { resource: "message:work/inbox/2", scope: { query: "x" } }));
    expect(isStale(next.messages)).toBe(true);
  });

  it("reads the counts again for a mailbox nested under the held one", () => {
    const s = shown(store, true);
    for (const resource of ["mailbox:work/inbox/Sub", "message:work/inbox/Sub/7"]) {
      const next = run(s, envelope("state.invalidate", { resource, scope: { query: "counts" } }));
      expect(isStale(next.mailboxes.work!)).toBe(true);
    }
    expect(isStale(run(s, envelope("state.remove", { resource: "message:work/inbox/Sub/7" })).mailboxes.work!)).toBe(true);
  });

  it("does not let a counts read sent before a patch settle the sidebar on the figures it predates", () => {
    let s = shown(store, true, 1);
    s = run(s, envelope("sync.completed", { account: "work", error: null, failed_mutations: 0 }));
    const gen = s.mailboxes.work!.gen;
    s = run(s, envelope("list.patch", patch(5, [ins(mail(5, { seen: false }))])));
    s = run(s, envelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } }));
    s = run(s, { type: "mailboxes_loaded", account: "work", gen, listing: sidebar(store) });
    expect(isStale(s.mailboxes.work!)).toBe(true);
  });

  /** The sidebar after a counts read goes out, `event` arrives, and the read's answer lands. */
  const countsAfter = (event: Action): boolean => {
    let s = shown(store, true, 1);
    s = run(s, envelope("sync.completed", { account: "work", error: null, failed_mutations: 0 }));
    const gen = s.mailboxes.work!.gen;
    s = run(s, event);
    s = run(s, { type: "mailboxes_loaded", account: "work", gen, listing: sidebar(store) });
    return isStale(s.mailboxes.work!);
  };

  it("reads the counts again when only a patch arrives while a counts read is out", () => {
    expect(countsAfter(envelope("list.patch", patch(5, [ins(mail(5, { seen: false }))])))).toBe(true);
  });

  it("reads the counts again when only a covered invalidate or remove arrives while a counts read is out", () => {
    expect([
      countsAfter(envelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } })),
      countsAfter(envelope("state.invalidate", { resource: "message:work/inbox/2" })),
      countsAfter(envelope("state.remove", { resource: "message:work/inbox/2" })),
    ]).toEqual([true, true, true]);
  });

  it("does not count in the totals a row a pending archive already took out", () => {
    let s = shown(store, true, 1);
    s = run(s, { type: "mutation_apply", batch: 1, kind: "archive", targets: [{ account: "work", row_id: 3 }] } as Action);
    expect([(s.messages.data as FlatList).total, inbox(s)?.total]).toEqual([3, 3]);
    s = run(s, envelope("list.patch", patch(5, [ins(mail(5, { seen: false }))])));
    expect(ids(s)).toEqual([5, 4, 2, 1]);
    expect([(s.messages.data as FlatList).total, inbox(s)?.total, inbox(s)?.unread]).toEqual([4, 4, 2]);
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

  /** What a list shows of a row, the pane-only fields a patch does not carry left out. */
  const drawn = (r: MessageListRow) => ({ ...r, uid: undefined, cc: undefined, reply_to: undefined, bcc: undefined });

  for (const seed of [1, 7, 42, 1234, 99991]) {
    it(`a random run of patches leaves the list and its counts a read gives (seed ${seed})`, () => {
      const rnd = rng(seed);
      const pick = <T>(xs: T[]): T => xs[Math.floor(rnd() * xs.length)];
      const store = new Map<number, Mail>();
      let next = 1;
      for (; next <= 30; next++) store.set(next, mail(next, { seen: rnd() < 0.6, secs: BASE + Math.floor(rnd() * 50) * 60 }));
      let s = shown(store, true);
      for (let round = 0; round < 60; round++) {
        const ops: ListPatchOp[] = [];
        const n = 1 + Math.floor(rnd() * 5);
        for (let k = 0; k < n; k++) {
          const roll = rnd();
          const held = [...store.values()];
          if (roll < 0.3 || held.length === 0) {
            const m = mail(next++, { seen: rnd() < 0.5, secs: BASE + Math.floor(rnd() * 50) * 60 });
            store.set(m.id, m);
            ops.push(ins(m));
          } else if (roll < 0.55) {
            const m = pick(held);
            store.delete(m.id);
            ops.push(rem(m));
          } else if (roll < 0.9) {
            const m = { ...pick(held), seen: rnd() < 0.5, flagged: rnd() < 0.3, subject: `S${round}.${k}` };
            store.set(m.id, m);
            ops.push(rnd() < 0.2 ? ins(m) : upd(m));
          } else {
            // Moved out and back in one patch: the same row, a new date.
            const m = pick(held);
            const back = { ...m, secs: BASE + Math.floor(rnd() * 50) * 60 };
            store.set(m.id, back);
            ops.push(rem(m), ins(back));
          }
        }
        s = run(s, envelope("list.patch", patch(store.size, ops)));
      }
      const want = read(store);
      const got = s.messages.data;
      expect(got?.kind).toBe("messages");
      if (got?.kind !== "messages") return;
      expect(got.rows.map(drawn)).toEqual(want.rows.map(drawn));
      expect(got.total).toBe(want.total);
      expect([inbox(s)?.total, inbox(s)?.unread]).toEqual([store.size, [...store.values()].filter((m) => !m.seen).length]);
      expect(isStale(s.messages)).toBe(false);
    });
  }
});
