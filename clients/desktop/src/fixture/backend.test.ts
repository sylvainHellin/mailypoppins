import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Channel, conversationListing, invoke, mock, resetMock, retiredOauth2Message, shellWord, threadListing } from "@/fixture/backend";
import type { GuiEvent } from "@/lib/gui-types";

describe("the fixture's printed mp commands", () => {
  it("quote an account name a shell would split, as the daemon's do (PERSO-199)", () => {
    expect(shellWord("work")).toBe("work");
    expect(shellWord("me@tum.de_2-x")).toBe("me@tum.de_2-x");
    expect(shellWord("TUM Mail")).toBe("'TUM Mail'");
    expect(shellWord("Bob's $HOME")).toBe("'Bob'\\''s $HOME'");
    expect(shellWord("")).toBe("''");
    const message = retiredOauth2Message("TUM Mail");
    expect(message).toContain("`mp config oauth2-login --account 'TUM Mail'`");
    expect(message).toContain("`mp config set-password --account 'TUM Mail'`");
  });
});

describe("the fixture's draft.resolve, as the daemon's (PERSO-395)", () => {
  beforeEach(() => resetMock());

  /** angebot-antwort's conflict copy `angebot-antwort.conflict.md`, under its own id. */
  function withCopy(id = "angebot-antwort-c", file = "angebot-antwort.conflict.md") {
    const [draft] = mock.drafts.work.drafts;
    draft.server = { state: "conflict", synced_at: null };
    const copy = { ...draft, id, path: `/fixture/work/drafts/${file}`, server: { state: "conflict" as const, synced_at: null } };
    mock.drafts.work.drafts.push(copy);
    return { draft, copy };
  }

  const refused = (why: string) => `draft.resolve: the daemon refused the call: ${why} (-32602)`;
  const ids = () => mock.drafts.work.drafts.map((d) => d.id);

  it("keeps the local text of a pair, retiring the draft", async () => {
    withCopy();
    const out = await invoke("draft_resolve", { account: "work", id: "angebot-antwort", keep: "local" });
    expect(out).toMatchObject({ id: "angebot-antwort-c", path: "/fixture/work/drafts/angebot-antwort.md", kept: "local", dropped: "angebot-antwort" });
    expect(ids()).not.toContain("angebot-antwort");
  });

  it("promotes a copy whose draft is gone on keep local, dropping nothing", async () => {
    const { draft } = withCopy();
    mock.drafts.work.drafts.splice(mock.drafts.work.drafts.indexOf(draft), 1);
    const out = await invoke("draft_resolve", { account: "work", id: "angebot-antwort-c", keep: "local" });
    expect(out).toMatchObject({ id: "angebot-antwort-c", path: "/fixture/work/drafts/angebot-antwort.md", kept: "local", dropped: null });
    expect(mock.drafts.work.drafts.find((d) => d.id === "angebot-antwort-c")?.path).toBe("/fixture/work/drafts/angebot-antwort.md");
  });

  it("refuses keep server on a copy whose draft is gone, in the daemon's words", async () => {
    const { draft } = withCopy();
    mock.drafts.work.drafts.splice(mock.drafts.work.drafts.indexOf(draft), 1);
    await expect(invoke("draft_resolve", { account: "work", id: "angebot-antwort-c", keep: "server" })).rejects.toMatchObject({
      code: -32602,
      message: refused(
        "mp://work/drafts/angebot-antwort-c is the conflict copy of mp://work/drafts/angebot-antwort, which is no longer in the drafts directory: there is no server text to keep, only --keep local",
      ),
    });
    expect(ids()).toContain("angebot-antwort-c");
  });

  it("refuses a draft with several copies, naming each", async () => {
    withCopy();
    withCopy("angebot-antwort-c2", "angebot-antwort.conflict-2.md");
    await expect(invoke("draft_resolve", { account: "work", id: "angebot-antwort", keep: "server" })).rejects.toMatchObject({
      message: refused(
        "mp://work/drafts/angebot-antwort has 2 conflict copies (mp://work/drafts/angebot-antwort-c, mp://work/drafts/angebot-antwort-c2); resolve each of them on its own",
      ),
    });
    expect(ids()).toEqual(expect.arrayContaining(["angebot-antwort", "angebot-antwort-c", "angebot-antwort-c2"]));
  });

  it("refuses either side while the copy's draft file does not parse", async () => {
    const { draft } = withCopy();
    mock.drafts.work.drafts.splice(mock.drafts.work.drafts.indexOf(draft), 1);
    mock.drafts.work.skipped.push({ path: "/fixture/work/drafts/angebot-antwort.md", error: "frontmatter: expected a mapping" });
    for (const keep of ["local", "server"]) {
      await expect(invoke("draft_resolve", { account: "work", id: "angebot-antwort-c", keep })).rejects.toMatchObject({
        message: refused(
          "mp://work/drafts/angebot-antwort-c is the conflict copy of mp://work/drafts/angebot-antwort, whose file /fixture/work/drafts/angebot-antwort.md does not parse: fix or close it first",
        ),
      });
    }
    expect(mock.drafts.work.drafts.find((d) => d.id === "angebot-antwort-c")?.path).toBe("/fixture/work/drafts/angebot-antwort.conflict.md");
  });

  it("refuses a draft with no copy as not in conflict", async () => {
    await expect(invoke("draft_resolve", { account: "work", id: "angebot-antwort", keep: "local" })).rejects.toMatchObject({
      message: refused("mp://work/drafts/angebot-antwort is not in conflict"),
    });
  });
});

describe("the performance harness's hooks (scripts/perf/)", () => {
  beforeEach(() => resetMock());

  it("fold the rows `mock.threads` names into one conversation", () => {
    const [a, b] = mock.rows.work.inbox;
    const before = conversationListing("work", "inbox").rows.length;
    mock.threads = { [a.message_id]: "<perf-thread@fixture.example>", [b.message_id]: "<perf-thread@fixture.example>" };
    const listing = conversationListing("work", "inbox");
    expect(listing.rows.length).toBe(before - 1);
    const folded = listing.rows.find((r) => r.thread_id === "<perf-thread@fixture.example>")!;
    expect(folded.count).toBe(2);
    expect([...folded.member_ids].sort()).toEqual([a.id, b.id].sort());
    expect(threadListing("work", b.id, "inbox")!.messages.map((m) => m.id).sort()).toEqual([a.id, b.id].sort());
  });

  it("tell the call observer of each invoke's start and of the answer it delivered, a rejection's as undefined", async () => {
    const seen: string[] = [];
    let answered: unknown = null;
    mock.callObserver = {
      start: (cmd) => seen.push(`start ${cmd}`),
      end: (cmd, result) => {
        seen.push(`end ${cmd}`);
        if (cmd === "list_mailboxes") answered = result;
      },
    };
    const listing = await invoke("list_mailboxes", { account: "work" });
    mock.failing.set("bootstrap", { kind: "protocol", message: "down", code: null });
    await expect(invoke("bootstrap")).rejects.toMatchObject({ message: "down" });
    expect(answered).toBe(listing);
    expect(seen).toEqual(["start list_mailboxes", "end list_mailboxes", "start bootstrap", "end bootstrap"]);
    resetMock();
    expect(mock.callObserver).toBeNull();
    expect(mock.threads).toEqual({});
  });

  it("tell the call observer how long each answer took to compute, and of each event pushed", async () => {
    const computed: [string, number][] = [];
    const events: string[] = [];
    mock.callObserver = { start: () => {}, end: () => {}, computed: (cmd, ms) => computed.push([cmd, ms]), event: (type) => events.push(type) };
    await invoke("list_messages", { account: "work", mailbox: "inbox" });
    await invoke("subscribe_events", { on_event: new Channel<GuiEvent>() });
    await Promise.resolve();
    expect(computed.map(([cmd]) => cmd)).toEqual(["list_messages", "subscribe_events"]);
    expect(computed.every(([, ms]) => ms >= 0)).toBe(true);
    expect(events).toEqual(["connection", "rebootstrapped"]);
  });
});

describe("the fixture's slow daemon (`mock.daemonDelayMs`, scripts/perf/)", () => {
  beforeEach(() => {
    resetMock();
    vi.useFakeTimers();
  });
  afterEach(() => vi.useRealTimers());

  it("holds the bootstrap event and the daemon's answers back by the delay, not the Tauri layer's own answers", async () => {
    mock.daemonDelayMs = 300;
    const got: string[] = [];
    const channel = new Channel<GuiEvent>();
    channel.onmessage = (e) => got.push(e.type);
    const settled = (cmd: string, args?: Record<string, unknown>) => invoke(cmd, args).then(() => got.push(`answer ${cmd}`));
    void settled("subscribe_events", { on_event: channel });
    void settled("connection_status");
    void settled("setting_get", { key: "theme" });
    void settled("version_info");
    void settled("update_status");
    void settled("list_accounts");
    await vi.advanceTimersByTimeAsync(0);
    expect([...got].sort()).toEqual(["answer connection_status", "answer setting_get", "answer subscribe_events", "answer update_status", "answer version_info", "connection"]);
    await vi.advanceTimersByTimeAsync(299);
    expect(got).not.toContain("rebootstrapped");
    expect(got).not.toContain("answer list_accounts");
    await vi.advanceTimersByTimeAsync(1);
    expect(got.slice(-2).sort()).toEqual(["answer list_accounts", "rebootstrapped"]);
  });

  it("is off after a reset: the bootstrap follows the subscription at once", async () => {
    mock.daemonDelayMs = 300;
    resetMock();
    expect(mock.daemonDelayMs).toBe(0);
    const got: string[] = [];
    const channel = new Channel<GuiEvent>();
    channel.onmessage = (e) => got.push(e.type);
    await invoke("subscribe_events", { on_event: channel });
    await Promise.resolve();
    expect(got).toEqual(["connection", "rebootstrapped"]);
  });
});
