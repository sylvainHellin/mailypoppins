// The requests a change costs the conversation list (unit F5b): without the
// capability `conversation.patch.complete` exactly what they were before the
// patch, pinned call by call; with it, no list read but on a reset.

import { act, cleanup, render, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import App from "@/App";
import { CONVERSATION_PATCH_CAPABILITY } from "@/app/conversationPatch";
import { initialState } from "@/app/state";
import { shellReady } from "@/test/render";
import { setWidth } from "@/test/setup";
import { CANNED_THREAD, conversationListing, emitEnvelope, mock, resetMock } from "@/test/tauri-mock";

/** The changes the default view meets: a flag or read in the shown mailbox, a move, a message elsewhere, a draft, a note, a sync tick. */
const CHANGES: [string, unknown][] = [
  ["state.invalidate", { resource: "message:work/inbox/1002", scope: { query: "list" } }],
  ["state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } }],
  ["state.remove", { resource: "message:work/inbox/1002" }],
  ["state.invalidate", { resource: "mailbox:work/sent", scope: { query: "counts" } }],
  ["draft.changed", { account: "work", id: "offsite-note", version: "v9" }],
  ["note.changed", { notes: [] }],
  ["sync.completed", { account: "work", error: null, failed_mutations: 0 }],
];

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Wait until no request has gone out for a while. */
async function settle(): Promise<void> {
  let seen = -1;
  while (seen !== mock.calls.length) {
    seen = mock.calls.length;
    await act(() => sleep(60));
  }
}

/** A request as the pin spells it: the command, and whether it reads conversations. */
const spelled = (c: { cmd: string; args: Record<string, unknown> | undefined }) => (c.args?.conversations === true ? `${c.cmd}:conversations` : c.cmd);

/** The app on the work inbox by conversation, its daemon naming the capability or not, and the requests each of `changes` costs. */
async function requestsPer(capable: boolean, changes: [string, unknown][]): Promise<string[][]> {
  resetMock();
  if (capable) mock.bootstrap.capabilities = [...mock.bootstrap.capabilities, CONVERSATION_PATCH_CAPABILITY];
  setWidth(1400);
  render(<App initial={initialState()} />);
  await shellReady();
  await waitFor(() => expect(document.querySelector(`[role="option"][data-thread-id="${CANNED_THREAD}"]`)).not.toBeNull());
  await settle();
  const out: string[][] = [];
  for (const [kind, payload] of changes) {
    const from = mock.calls.length;
    act(() => emitEnvelope(kind, payload));
    await settle();
    out.push(mock.calls.slice(from).map(spelled));
  }
  cleanup();
  return out;
}

describe("the requests a change of the conversation list costs", () => {
  it("are, without the capability, those before the conversation patch, call by call", async () => {
    const both = ["list_mailboxes", "list_messages:conversations"];
    expect(await requestsPer(false, CHANGES)).toEqual([both, both, both, both, both, ["list_messages:conversations"], both]);
  });

  it("read no list with the capability, and the list once on a reset", async () => {
    const listing = conversationListing("work", "inbox");
    const set = { op: "set", thread_id: listing.rows[0].thread_id, rows: [listing.rows[0]] };
    const got = await requestsPer(true, [
      ...CHANGES,
      ["conversation.patch", { account: "work", mailbox: "inbox", ops: [set] }],
      ["conversation.patch", { account: "work", mailbox: "inbox", ops: [{ op: "reset" }] }],
    ]);
    const reads = got.map((calls) => calls.filter((c) => c === "list_messages:conversations").length);
    expect(reads).toEqual([...CHANGES.map(() => 0), 0, 1]);
  });
});
