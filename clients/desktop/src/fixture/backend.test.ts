import { beforeEach, describe, expect, it } from "vitest";
import { conversationListing, invoke, mock, resetMock, retiredOauth2Message, shellWord, threadListing } from "@/fixture/backend";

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
});
