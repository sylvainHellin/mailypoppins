// What a cursor move renders (the desktop perf campaign, unit F3): each
// component reads the slice of the store it shows (app/store.tsx), so a move
// in the list renders the list pane, the row that loses the cursor and the
// row that gains it, and leaves the closed dialogs, the sidebar and the
// status line alone; a change the list does not show renders no row.

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import App from "@/App";
import { FILTER_INPUT_ID } from "@/app/actions";
import { initialState } from "@/app/state";
import { shellReady } from "@/test/render";
import { countRenders, type Renders } from "@/test/renders";
import { flatState } from "@/test/prefs";
import { setWidth } from "@/test/setup";
import { CANNED_THREAD, emitEnvelope, mock, resetMock } from "@/test/tauri-mock";

type Row = (typeof mock.rows)["work"]["inbox"][number];

/** `n` rows of `work/inbox`, each its own conversation, an hour apart. */
function bigInbox(n: number): void {
  const proto = mock.rows.work.inbox[0];
  const rows: Row[] = [];
  let t = Date.UTC(2030, 0, 1);
  for (let i = 1; i <= n; i++) {
    t -= 3_600_000;
    const d = new Date(t).toISOString().slice(0, 19);
    rows.push({
      ...proto,
      id: 50_000 + i,
      uid: 50_000 + i,
      message_id: `<renders-${i}@fixture.example>`,
      selector: `mp://work/inbox/renders-${i}@fixture.example`,
      from: `Sender ${i} <sender${i}@example.com>`,
      subject: `Message ${i}`,
      date_sort: d,
      date_display: d,
      flags: { seen: true, answered: false, forwarded: false, flagged: false },
      has_attachments: false,
      is_invite: false,
    } as Row);
  }
  mock.rows.work.inbox = [...rows, ...mock.rows.work.inbox];
}

const ROWS = ["MessageRow", "ConversationRow", "ConversationMemberRow", "DraftRow"];
const rowRenders = (r: Renders) => ROWS.reduce((n, name) => n + r.count(name), 0);
const cursorPos = () => Number(document.querySelector('[role="option"][data-cursor="true"]')?.getAttribute("aria-posinset"));
const settle = () => act(() => new Promise((r) => setTimeout(r, 300)));

const MODES = [
  { mode: "flat", initial: flatState, label: () => `${mock.rows.work.inbox.length} messages` },
  { mode: "conversation", initial: () => initialState(), label: () => "208 conversations" },
] as const;

/** The app on a 200-row inbox, its dialog chunks loaded and the cursor on a row. */
async function onTheList(mode: (typeof MODES)[number]) {
  resetMock();
  bigInbox(200);
  setWidth(1400);
  const user = userEvent.setup();
  render(<App initial={mode.initial()} />);
  await shellReady();
  await waitFor(() => expect(screen.getByText(mode.label())).toBeInTheDocument());
  await user.keyboard("j");
  await waitFor(() => expect(cursorPos()).toBeGreaterThan(0));
  await settle();
  return { user };
}

/** The renders of one `j`, until the reader has shown the new message. */
async function oneMove(user: ReturnType<typeof userEvent.setup>): Promise<Renders> {
  const from = cursorPos();
  const stop = countRenders();
  await user.keyboard("j");
  await waitFor(() => expect(cursorPos()).toBe(from + 1));
  await settle();
  return stop();
}

describe.each(MODES)("a cursor move in the $mode list", (mode) => {
  it("renders the two rows the cursor leaves and reaches, and no other", async () => {
    const { user } = await onTheList(mode);
    const r = await oneMove(user);
    expect(rowRenders(r)).toBe(2);
    // What sits around the list shows nothing a move changes.
    for (const name of ["AppSidebar", "StatusRegion", "ActivityStack", "ListHeader"]) {
      expect([name, r.count(name)]).toEqual([name, 0]);
    }
  });

  it("renders none of the two rows' controls, which show the same value before and after", async () => {
    const { user } = await onTheList(mode);
    const r = await oneMove(user);
    // Only the cursor moved: the mark box, the unread and flag toggles, the
    // note glyph and the buttons and icons under them draw what they drew.
    for (const name of ["MarkBox", "UnreadToggle", "FlagToggle", "NoteGlyph", "RowButton"]) {
      expect([name, r.count(name)]).toEqual([name, 0]);
    }
  });

  it("renders no closed dialog, nor the wrapper that loads it", async () => {
    const { user } = await onTheList(mode);
    const r = await oneMove(user);
    for (const name of ["Lazy", "Dialog", "DialogPortal", "CommandPalette", "KeyHelp", "MovePicker", "ComposeWizard", "ActivityLogDialog"]) {
      expect([name, r.count(name)]).toEqual([name, 0]);
    }
  });

  it("renders nothing of the list's header: its title, filter field and buttons", async () => {
    const { user } = await onTheList(mode);
    const r = await oneMove(user);
    for (const name of ["ListHeader", "Input", "Search", "Server", "StickyNote", "SlidersHorizontal"]) {
      expect([name, r.count(name)]).toEqual([name, 0]);
    }
  });

  it("renders neither the list nor its rows when only an operation's progress changes", async () => {
    await onTheList(mode);
    const stop = countRenders();
    act(() => emitEnvelope("operation.progress", { operation_id: "op-renders", phase: "fetch", done: 3, total: 10 }));
    await settle();
    const r = stop();
    expect(r.count("MessageListPane")).toBe(0);
    expect(rowRenders(r)).toBe(0);
  });

  it("renders no loader when only an operation's progress changes", async () => {
    await onTheList(mode);
    const stop = countRenders();
    act(() => emitEnvelope("operation.progress", { operation_id: "op-renders", phase: "fetch", done: 3, total: 10 }));
    await settle();
    expect(stop().count("DataSync")).toBe(0);
  });
});

// The other rows a cursor walks, a conversation's members, the drafts and
// the search hits, hand their controls a handler the list keeps across
// moves, so a move renders none of their controls either; a handler made
// afresh at each render, in the row or in the list, would render them all.
describe("a cursor move among the other rows", () => {
  const CONTROLS = ["MarkBox", "UnreadToggle", "FlagToggle", "NoteGlyph"];
  const cursorRow = () => document.querySelector<HTMLElement>('[role="option"][data-cursor="true"]');

  /** The renders of one `j` from the cursor row, until the cursor stands on the next row. */
  async function oneMoveFrom(user: ReturnType<typeof userEvent.setup>): Promise<Renders> {
    await settle();
    const from = cursorRow();
    expect(from).not.toBeNull();
    const stop = countRenders();
    await user.keyboard("j");
    await waitFor(() => expect(cursorRow()).not.toBe(from));
    await settle();
    return stop();
  }

  function onTheApp(initial: () => ReturnType<typeof initialState>) {
    resetMock();
    setWidth(1400);
    const user = userEvent.setup();
    render(<App initial={initial()} />);
    return user;
  }

  function expectNoControl(r: Renders, row: string) {
    expect(r.count(row)).toBeGreaterThan(0);
    for (const name of CONTROLS) expect([name, r.count(name)]).toEqual([name, 0]);
  }

  it("renders none of the controls of a conversation's members", async () => {
    const user = onTheApp(() => initialState());
    await shellReady();
    const offsite = () => document.querySelector<HTMLElement>(`[role="option"][data-thread-id="${CANNED_THREAD}"]`)!;
    await waitFor(() => expect(offsite()).not.toBeNull());
    await user.click(offsite());
    await user.keyboard("l");
    await waitFor(() => expect(document.querySelectorAll('[role="option"][data-member]')).toHaveLength(4));
    await user.keyboard("jj");
    await waitFor(() => expect(cursorRow()?.getAttribute("data-member")).toBe("row:1000"));
    const r = await oneMoveFrom(user);
    expect(cursorRow()?.getAttribute("data-member")).toBe("row:1010");
    expectNoControl(r, "ConversationMemberRow");
  });

  it("renders none of the controls of the drafts", async () => {
    const user = onTheApp(flatState);
    await shellReady();
    await user.keyboard("2");
    await screen.findByRole("listbox", { name: "Drafts messages" });
    // The cursor stands on the first of the two drafts.
    await waitFor(() => expect(cursorRow()?.getAttribute("aria-posinset")).toBe("1"));
    const r = await oneMoveFrom(user);
    expect(cursorRow()?.getAttribute("aria-posinset")).toBe("2");
    expectNoControl(r, "DraftRow");
  });

  it("renders none of the controls of the search hits", async () => {
    const user = onTheApp(flatState);
    await shellReady();
    await user.click(document.getElementById(FILTER_INPUT_ID)!);
    await user.keyboard("ledger{Meta>}{Enter}{/Meta}");
    const hits = await screen.findByRole("listbox", { name: /^Search results for/ });
    await waitFor(() => expect(within(hits).getAllByRole("option")).toHaveLength(3));
    await user.keyboard("j");
    await waitFor(() => expect(cursorRow()).not.toBeNull());
    const r = await oneMoveFrom(user);
    expectNoControl(r, "SearchHitRow");
  });
});
