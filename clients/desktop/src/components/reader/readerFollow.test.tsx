// The reader keeping up with the selection: one request per message newly
// shown, none for one shown recently, nothing for the messages a burst passes
// over, and no message but the selected one ever shown.

import { act, fireEvent, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import * as cmd from "@/lib/commands";
import { renderApp, shellReady } from "@/test/render";
import { article, calls, frame, idle, metaCalls, press, reader, readerCalls, selectedRow, shown, type User } from "@/test/reader";
import { emitEnvelope, mock } from "@/test/tauri-mock";

describe("the reader's requests per move", () => {
  it("a move onto a message not shown before costs at most one request, and the note band reads nothing for a row without a note", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    await press(user, "j");
    const from = mock.calls.length;
    await press(user, "j");
    await press(user, "j");
    await press(user, "j");
    // Three moves, each onto a message never shown: at most one read each, the read ahead included.
    expect(readerCalls(from)).toBeLessThanOrEqual(3);
    expect(calls("note_get", from)).toBe(0);
  });

  it("going back to a message shown a moment ago asks nothing", async () => {
    const { user } = renderApp();
    await shellReady();
    const first = await press(user, "j");
    const second = await press(user, "j");
    await press(user, "j");
    const from = mock.calls.length;
    expect(await press(user, "k")).toBe(second);
    expect(await press(user, "k")).toBe(first);
    expect(metaCalls(from)).toBe(0);
  });

  it("still reads the band of a row that carries a note, and shows the note", async () => {
    const { user } = renderApp();
    await shellReady();
    await act(async () => {
      await cmd.noteSet({ selector: "mp://work/inbox/quarterly-ledger-review-1001@fixture.example", text: "Check the totals" });
    });
    await idle();
    const from = mock.calls.length;
    await press(user, "j");
    expect(calls("note_get", from)).toBe(1);
    expect(within(reader()).getByText(/Check the totals/)).toBeInTheDocument();
  });
});

describe("the reader's recent messages are dropped by what changes them", () => {
  /** Show 1001 to 1004, and come back up to 1003 once `change` happened. */
  async function backAfter(user: User, change: () => void) {
    await press(user, "j");
    await press(user, "j");
    const a = await press(user, "j");
    await press(user, "j");
    act(change);
    await idle();
    const from = mock.calls.length;
    await user.keyboard("k");
    expect(await shown()).toBe(a);
    // The reads of 1003 alone: the read ahead of 1002 the change also dropped may follow.
    return mock.calls.slice(from).filter((c) => c.cmd === "message_html_meta" && (c.args as { row_id?: number })?.row_id === 1003).length;
  }

  it("a state.invalidate of the account's mail reads the message again", async () => {
    const { user } = renderApp();
    await shellReady();
    expect(await backAfter(user, () => emitEnvelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } }))).toBe(1);
  });

  it("a state.invalidate of another account's mail keeps it", async () => {
    const { user } = renderApp();
    await shellReady();
    expect(await backAfter(user, () => emitEnvelope("state.invalidate", { resource: "mailbox:home/inbox", scope: { query: "counts" } }))).toBe(0);
  });

  it("a state.remove of one of the account's messages reads it again", async () => {
    const { user } = renderApp();
    await shellReady();
    expect(await backAfter(user, () => emitEnvelope("state.remove", { resource: "message:work/inbox/9" }))).toBe(1);
  });

  it("a message.body_fetched of the message reads it again", async () => {
    const { user } = renderApp();
    await shellReady();
    expect(await backAfter(user, () => emitEnvelope("message.body_fetched", { account: "work", row_id: 1003 }))).toBe(1);
  });

  it("a flag set on a message shows on it when the reader comes back, without a read", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    await press(user, "j");
    await press(user, "j");
    await user.click(within(reader()).getByTitle("Toggle flag (*)"));
    await waitFor(() => expect(within(reader()).getByRole("list", { name: "Flags" })).toHaveTextContent("flagged"));
    await idle();
    await press(user, "j");
    const from = mock.calls.length;
    await user.keyboard("k");
    await shown();
    expect(within(reader()).getByRole("list", { name: "Flags" })).toHaveTextContent("flagged");
    expect(metaCalls(from)).toBe(0);
  });
});

describe("a list reload", () => {
  // The perf harness's 50 000-message runs press j once and then send a
  // state.invalidate: the read ahead that move still owed can land inside
  // the reload. It is the move's one read ahead, delayed, never a second.
  it("lets a read ahead still owed happen once, after it, and reads the shown message no more", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    const from = mock.calls.length;
    await user.keyboard("j");
    const label = await shown();
    act(() => emitEnvelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } }));
    await idle();
    expect(await shown()).toBe(label);
    await idle();
    const after = mock.calls.slice(from);
    expect(after.some((c) => c.cmd === "list_messages")).toBe(true);
    const reads = (rowId: number) => after.filter((c) => c.cmd === "message_html_meta" && (c.args as { row_id?: number })?.row_id === rowId).length;
    // 1002 came from the first move's read ahead; 1003 is the second's.
    expect(reads(1002)).toBe(0);
    expect(reads(1003)).toBe(1);
    expect(after.filter((c) => c.cmd === "message_html_meta").length).toBe(1);
  });
});

describe("a burst of moves", () => {
  it("reads none of the messages it passes over, and shows the one it lands on", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    const from = mock.calls.length;
    // jsdom renders the whole app on each key, which on a busy machine takes
    // longer than a held key's repeat: the clock runs twenty times slower
    // while the keys go in, so they come as close together as a person's.
    const real = performance.now.bind(performance);
    const start = real();
    const slow = vi.spyOn(performance, "now").mockImplementation(() => start + (real() - start) / 20);
    try {
      await user.keyboard("jjjjj");
    } finally {
      slow.mockRestore();
    }
    const label = await shown();
    // The reads up to the row it landed on, the read ahead past it left out:
    // at most one for the first move of the burst, which cannot know a burst
    // follows, and the landing's own.
    const landed = Number(selectedRow()?.getAttribute("data-row-id"));
    const upTo = mock.calls.slice(from).filter((c) => c.cmd === "message_html_meta" && ((c.args as { row_id?: number })?.row_id ?? 0) <= landed);
    expect(landed).toBeGreaterThan(1004);
    expect(upTo.length).toBeLessThanOrEqual(2);
    expect(selectedRow()?.textContent).toContain(label);
    await waitFor(() => expect(frame()?.getAttribute("title")).toBe(`Message body: ${label}`));
  });

  it("never shows a message other than the selected one", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    const wrong: string[] = [];
    const watch = new MutationObserver(() => {
      const l = article()?.getAttribute("aria-label");
      const row = selectedRow()?.textContent ?? "";
      if (l && !row.includes(l)) wrong.push(l);
      const f = frame();
      const t = f && !f.classList.contains("invisible") ? f.getAttribute("title")?.replace(/^Message body: /, "") : null;
      if (t && !row.includes(t)) wrong.push(`frame ${t}`);
    });
    watch.observe(reader(), { subtree: true, childList: true, attributes: true });
    await user.keyboard("jjjj");
    await shown();
    fireEvent.load(frame()!);
    await idle();
    await user.keyboard("kk");
    await shown();
    await idle();
    watch.disconnect();
    expect(wrong).toEqual([]);
  });
});
