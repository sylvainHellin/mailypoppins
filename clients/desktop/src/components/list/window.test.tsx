// The windowed message list: only the rows in and near the viewport are
// mounted, whatever the mailbox's size, and every list behaviour holds
// across rows that are not: the moves and jumps with the focus on the
// cursor row and that row in view, the marks, the scrollbar's full height,
// a wheel scroll, a refetch and the screen-reader positions.
//
// jsdom lays nothing out: the scroll box answers a client height of 0, which
// the window reads as its 800 px fallback, and setting `scrollTop` fires no
// scroll event, so a test that scrolls dispatches the event itself.

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import App from "@/App";
import { initialState } from "@/app/state";
import { ROW_HEIGHT } from "@/components/list/useWindow";

/** The list pane's renders, which each call the window hook once. */
const renders = vi.hoisted(() => ({ n: 0 }));
vi.mock("@/components/list/useWindow", async (load) => {
  const m = await load<typeof import("@/components/list/useWindow")>();
  return {
    ...m,
    useWindow: (...args: Parameters<typeof m.useWindow>) => {
      renders.n++;
      return m.useWindow(...args);
    },
  };
});
import { renderApp, shellReady } from "@/test/render";
import { countRenders } from "@/test/renders";
import { setWidth } from "@/test/setup";
import { CANNED_THREAD, emitEnvelope, mock, resetMock } from "@/test/tauri-mock";

const N = 300;
const VIEWPORT = 800;
/** More than a window holds: 800 / 64 visible rows and the overscan on each side. */
const MOUNT_BOUND = 60;

type Row = (typeof mock.rows)["work"]["inbox"][number];

/**
 * `n` rows of `work/inbox`, an hour apart back from `newest`, subject
 * `Message <i>` with i from 1; `keep` keeps the fixture's rows after them.
 */
function bigInbox(n: number, newest = Date.UTC(2026, 10, 30, 12, 0, 0), keep = false): void {
  const proto = mock.rows.work.inbox[0];
  const rows: Row[] = [];
  let t = newest;
  for (let i = 1; i <= n; i++) {
    t -= 3_600_000;
    const d = new Date(t).toISOString().slice(0, 19);
    rows.push({
      ...proto,
      id: 50_000 + i,
      uid: 50_000 + i,
      message_id: `<window-${i}@fixture.example>`,
      selector: `mp://work/inbox/window-${i}@fixture.example`,
      from: `Sender ${i} <sender${i}@example.com>`,
      subject: `Message ${i}`,
      date_sort: d,
      date_display: d,
      flags: { seen: true, answered: false, forwarded: false, flagged: false },
      has_attachments: false,
      is_invite: false,
    } as Row);
  }
  mock.rows.work.inbox = keep ? [...rows, ...mock.rows.work.inbox] : rows;
}

const listbox = () => screen.getByRole("listbox", { name: "Inbox messages" });
const scrollBox = () => listbox().parentElement as HTMLElement;
const options = () => [...listbox().querySelectorAll<HTMLElement>('[role="option"]')];
const cursorRow = () => listbox().querySelector<HTMLElement>('[role="option"][data-cursor="true"]');
const pos = (el: Element | null) => Number(el?.getAttribute("aria-posinset"));

/** The listbox's height as the scrollbar sees it: its padding and every child's set height. */
function totalHeight(): number {
  const box = listbox();
  const px = (v: string) => (v ? parseFloat(v) : 0);
  let h = px(box.style.paddingTop) + px(box.style.paddingBottom);
  // A pinned row is out of the flow and adds nothing.
  for (const c of box.children) if ((c as HTMLElement).style.position !== "absolute") h += px((c as HTMLElement).style.height);
  return h;
}

/** The cursor row lies inside the scroll box's viewport of `viewport` px. */
function inView(row: HTMLElement | null, viewport = VIEWPORT): boolean {
  const top = (pos(row) - 1) * ROW_HEIGHT;
  const st = scrollBox().scrollTop;
  return top >= st && top + ROW_HEIGHT <= st + viewport;
}

/** The rows in the window's flow, which the viewport at `scrollTop` must lie among. */
function flowPositions(): number[] {
  return options()
    .filter((o) => o.style.position !== "absolute")
    .map(pos);
}

/**
 * Give every message list's scroll box, mounted now or later, a laid-out
 * height of `px` for the length of `body`, as a browser would: jsdom answers
 * 0. The box is the scrolling sibling of the pane's header, sized by the pane
 * whatever it holds, so it has its height while the list still loads.
 */
async function withListHeight(px: number, body: () => Promise<void>): Promise<void> {
  Object.defineProperty(HTMLElement.prototype, "clientHeight", {
    configurable: true,
    get(this: HTMLElement) {
      const listBox = this.classList.contains("overflow-y-auto") && this.previousElementSibling?.tagName === "HEADER";
      return listBox ? px : 0;
    },
  });
  try {
    await body();
  } finally {
    delete (HTMLElement.prototype as { clientHeight?: number }).clientHeight;
  }
}

async function bigApp() {
  const app = renderApp(1400, () => bigInbox(N));
  await shellReady();
  await waitFor(() => expect(screen.getByText(`${N} messages`)).toBeInTheDocument());
  return app;
}

describe("the windowed message list", () => {
  it("mounts a bounded slice of a long list, with the full height and every row's position in the set", async () => {
    await bigApp();
    expect(options().length).toBeGreaterThan(10);
    expect(options().length).toBeLessThanOrEqual(MOUNT_BOUND);
    expect(totalHeight()).toBe(N * ROW_HEIGHT);
    expect(options().map(pos)).toEqual(options().map((_, i) => i + 1));
    for (const o of options()) expect(o).toHaveAttribute("aria-setsize", String(N));
  });

  it("G and gg move the cursor to the last and first row, keep the focus on it and show it", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));

    await user.keyboard("G");
    await waitFor(() => expect(pos(cursorRow())).toBe(N));
    expect(cursorRow()).toHaveAccessibleName(new RegExp(`Message ${N},`));
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    expect(inView(cursorRow())).toBe(true);
    expect(options().length).toBeLessThanOrEqual(MOUNT_BOUND);
    expect(totalHeight()).toBe(N * ROW_HEIGHT);

    await user.keyboard("gg");
    await waitFor(() => expect(pos(cursorRow())).toBe(1));
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    expect(inView(cursorRow())).toBe(true);
    expect(scrollBox().scrollTop).toBe(0);
  });

  it("gg after G shows the first row even after the scroll event G's own scroll fires", async () => {
    // A browser answers G's scroll with a scroll event at the position the
    // window already holds; that event once left React an update that made
    // the next render drop gg's reveal and put the box back at the bottom.
    const { user } = await bigApp();
    await user.keyboard("j");
    await user.keyboard("G");
    await waitFor(() => expect(pos(cursorRow())).toBe(N));
    expect(scrollBox().scrollTop).toBe(N * ROW_HEIGHT - VIEWPORT);
    act(() => {
      fireEvent.scroll(scrollBox());
    });
    await user.keyboard("gg");
    await waitFor(() => expect(pos(cursorRow())).toBe(1));
    // The reader's load re-renders the list after the move.
    await waitFor(() => expect(within(screen.getByRole("complementary", { name: "Reader" })).getByRole("heading", { name: "Message 1" })).toBeInTheDocument());
    await user.keyboard("j");
    await waitFor(() => expect(pos(cursorRow())).toBe(2));
    expect(scrollBox().scrollTop).toBe(0);
    expect(inView(cursorRow())).toBe(true);
    expect(document.activeElement).toBe(cursorRow());
  });

  it("j and k past the viewport's bottom and top edges scroll by the rows crossed, the cursor row focused and in view", async () => {
    const { user } = await bigApp();
    // The viewport holds 12.5 rows: the 14th row is the first past its bottom edge.
    await user.keyboard("j".repeat(14));
    await waitFor(() => expect(pos(cursorRow())).toBe(14));
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    expect(inView(cursorRow())).toBe(true);
    // Nearest: the row sits on the viewport's bottom edge.
    expect(scrollBox().scrollTop).toBe(14 * ROW_HEIGHT - VIEWPORT);
    expect(options().length).toBeLessThanOrEqual(MOUNT_BOUND);

    await user.keyboard("G");
    await waitFor(() => expect(pos(cursorRow())).toBe(N));
    // Rows N-11 to N lie wholly in view after G.
    await user.keyboard("k".repeat(11));
    await waitFor(() => expect(pos(cursorRow())).toBe(N - 11));
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    expect(inView(cursorRow())).toBe(true);
    // Moving up inside the viewport does not scroll; past its top edge it scrolls by the rows crossed.
    expect(scrollBox().scrollTop).toBe(N * ROW_HEIGHT - VIEWPORT);
    await user.keyboard("k".repeat(3));
    await waitFor(() => expect(pos(cursorRow())).toBe(N - 14));
    expect(scrollBox().scrollTop).toBe((N - 15) * ROW_HEIGHT);
    expect(document.activeElement).toBe(cursorRow());
  });

  it("shows the cursor row in a box shorter than the fallback height when the list mounts again", async () => {
    // Unzooming the reader mounts the list anew: its first render cannot
    // measure the box yet, and the row it reveals must still end up in view.
    await withListHeight(600, async () => {
      const { user } = await bigApp();
      await user.keyboard("j");
      await user.keyboard("G");
      await user.keyboard("k".repeat(3));
      await waitFor(() => expect(pos(cursorRow())).toBe(N - 3));
      expect(inView(cursorRow(), 600)).toBe(true);
      await waitFor(() => expect(document.getElementById("mp-reader-scroll")).not.toBeNull());
      act(() => document.getElementById("mp-reader-scroll")?.focus());

      await user.keyboard("z");
      await waitFor(() => expect(screen.queryByRole("listbox")).toBeNull());
      await user.keyboard("z");
      await waitFor(() => expect(cursorRow()).not.toBeNull());
      expect(pos(cursorRow())).toBe(N - 3);
      expect(inView(cursorRow(), 600)).toBe(true);
      // The window's own rows cover the viewport, not only the pinned cursor row.
      const first = Math.floor(scrollBox().scrollTop / ROW_HEIGHT) + 1;
      expect(flowPositions()).toContain(first);
      expect(flowPositions()).toContain(pos(cursorRow()));
    });
  });

  it("a page move lands on the row a page further, mounted and focused", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await user.keyboard("{PageDown}{PageDown}{PageDown}");
    await waitFor(() => expect(pos(cursorRow())).toBeGreaterThan(20));
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    expect(inView(cursorRow())).toBe(true);
  });

  it("marks a range across rows that are not mounted", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await user.keyboard("v");
    await user.keyboard("G");
    await waitFor(() => expect(pos(cursorRow())).toBe(N));
    await user.keyboard("{Shift>}");
    await user.click(cursorRow()!);
    await user.keyboard("{/Shift}");
    await waitFor(() => expect(screen.getByText(`${N} marked`)).toBeInTheDocument());
    // aria-selected names the marks on every mounted row, the last one too.
    for (const o of options()) expect(o).toHaveAttribute("aria-selected", "true");
  });

  it("a wheel scroll mounts the rows it shows and keeps the focused cursor row mounted", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    const focused = cursorRow();
    act(() => {
      scrollBox().scrollTop = 150 * ROW_HEIGHT;
      fireEvent.scroll(scrollBox());
    });
    await waitFor(() => expect(screen.getByRole("option", { name: /Message 151,/ })).toBeInTheDocument());
    expect(screen.getByRole("option", { name: /Message 160,/ })).toBeInTheDocument();
    expect(options().length).toBeLessThanOrEqual(MOUNT_BOUND);
    expect(totalHeight()).toBe(N * ROW_HEIGHT);
    // The focused row stays the same node, so the focus stays on the list.
    expect(cursorRow()).toBe(focused);
    expect(document.activeElement).toBe(focused);
    // The scroll is the user's: no re-render pulls it back to the cursor.
    expect(scrollBox().scrollTop).toBe(150 * ROW_HEIGHT);
    // The next move goes on from the cursor and brings it back into view.
    await user.keyboard("j");
    await waitFor(() => expect(pos(cursorRow())).toBe(2));
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    expect(inView(cursorRow())).toBe(true);
  });

  it("renders the list pane once per commit on a move inside the viewport, with no render React throws away", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await waitFor(() => expect(pos(cursorRow())).toBe(1));
    await act(() => new Promise((r) => setTimeout(r, 300)));
    const before = renders.n;
    const stop = countRenders();
    await user.keyboard("j");
    await waitFor(() => expect(pos(cursorRow())).toBe(2));
    await act(() => new Promise((r) => setTimeout(r, 300)));
    const committed = stop().count("MessageListPane");
    expect(committed).toBeGreaterThan(0);
    // StrictMode (renderApp) calls each render twice; setting state while
    // rendering would run the pane once more before its commit.
    expect(renders.n - before).toBe(2 * committed);
  });

  it("renders the list on a scroll only when the scroll moves the window's rows", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await waitFor(() => expect(document.activeElement).toBe(cursorRow()));
    const scrollTo = (top: number) =>
      act(() => {
        scrollBox().scrollTop = top;
        fireEvent.scroll(scrollBox());
      });
    // Small steps inside the first row: the same rows stay in the window.
    const before = renders.n;
    for (const top of [8, 20, 33, 47, 60]) scrollTo(top);
    expect(renders.n).toBe(before);
    // A step past a row's edge moves the window and renders it.
    scrollTo(5 * ROW_HEIGHT + 3);
    expect(renders.n).toBeGreaterThan(before);
    expect(Math.max(...flowPositions())).toBe(5 + Math.ceil(VIEWPORT / ROW_HEIGHT) + 10);
    // The next move reveals from where the box is, not from the last render's
    // top: row 18 ends 8 px above the box's bottom edge, so it is in view and
    // nothing scrolls; a reveal from the rendered top, 37 px higher, would
    // pull the box 8 px up.
    const moved = renders.n;
    const top = 5 * ROW_HEIGHT + 40;
    scrollTo(top);
    expect(renders.n).toBe(moved);
    await user.click(screen.getByRole("option", { name: /Message 18,/ }));
    await waitFor(() => expect(pos(cursorRow())).toBe(18));
    expect(scrollBox().scrollTop).toBe(top);
    expect(inView(cursorRow())).toBe(true);
  });

  it("expands and collapses a conversation at the end of a long list, the height and positions following", async () => {
    // Every account by conversation; the generated rows are newer than the
    // fixture's, so the fixture's conversations, the canned thread among them, come last.
    resetMock();
    bigInbox(N, Date.UTC(2030, 0, 1), true);
    setWidth(1400);
    const user = userEvent.setup();
    render(<App initial={initialState()} />);
    await shellReady();
    const conversations = N + 8;
    await waitFor(() => expect(screen.getByText(`${conversations} conversations`)).toBeInTheDocument());
    expect(options().length).toBeLessThanOrEqual(MOUNT_BOUND);

    await user.keyboard("j");
    await user.keyboard("G");
    await waitFor(() => expect(pos(cursorRow())).toBe(conversations));
    const offsite = () => listbox().querySelector<HTMLElement>(`[role="option"][data-thread-id="${CANNED_THREAD}"]`);
    for (let i = 0; i < 8 && cursorRow() !== offsite(); i++) await user.keyboard("k");
    expect(cursorRow()).toBe(offsite());
    const at = pos(offsite());

    await user.keyboard("{Enter}");
    await waitFor(() => expect(listbox().querySelectorAll('[role="option"][data-member]')).toHaveLength(4));
    expect(offsite()).toHaveAttribute("aria-expanded", "true");
    expect(document.activeElement).toBe(offsite());
    expect(totalHeight()).toBe((conversations + 4) * ROW_HEIGHT);
    const members = [...listbox().querySelectorAll('[role="option"][data-member]')];
    expect(members.map(pos)).toEqual([at + 1, at + 2, at + 3, at + 4]);
    for (const o of options()) expect(o).toHaveAttribute("aria-setsize", String(conversations + 4));

    await user.keyboard("h");
    await waitFor(() => expect(listbox().querySelectorAll('[role="option"][data-member]')).toHaveLength(0));
    expect(document.activeElement).toBe(offsite());
    expect(totalHeight()).toBe(conversations * ROW_HEIGHT);
    expect(inView(offsite())).toBe(true);
  });

  it("shows the rows at the list's new end and its tab stop when a refetch shrinks it below the window", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await user.keyboard("G");
    await waitFor(() => expect(pos(cursorRow())).toBe(N));
    // The 20 newest stay; the cursor's row, the oldest, is gone.
    mock.rows.work.inbox = mock.rows.work.inbox.slice(0, 20);
    act(() => emitEnvelope("state.invalidate", { resource: "mailbox:work/inbox", scope: {} }));
    await waitFor(() => expect(screen.getByText("20 messages")).toBeInTheDocument());
    await waitFor(() => expect(options().length).toBeGreaterThan(0));
    for (const o of options()) expect(o).toHaveAttribute("aria-setsize", "20");
    expect(totalHeight()).toBe(20 * ROW_HEIGHT);
    // The box can scroll no further than the shorter list's end, and the
    // window holds the rows there.
    const top = Math.min(scrollBox().scrollTop, 20 * ROW_HEIGHT - VIEWPORT);
    expect(flowPositions()).toContain(Math.floor(top / ROW_HEIGHT) + 1);
    expect(flowPositions()).toContain(20);
    // The selected row went with the refetch, so no row is the cursor, and
    // the list's tab stop, its first row, stays mounted for Tab to reach.
    expect(cursorRow()).toBeNull();
    expect(listbox().querySelector('[role="option"][tabindex="0"]')).toHaveAttribute("aria-posinset", "1");
  });

  it("shows the new mailbox's rows after switching from a list scrolled to its end", async () => {
    const { user } = await bigApp();
    await user.keyboard("j");
    await user.keyboard("G");
    await waitFor(() => expect(pos(cursorRow())).toBe(N));
    await user.keyboard("4");
    const archive = await screen.findByRole("listbox", { name: "Archive messages" });
    await waitFor(() => expect(archive.querySelectorAll('[role="option"]').length).toBeGreaterThan(0));
    const rows = [...archive.querySelectorAll<HTMLElement>('[role="option"]')];
    const count = Number(rows[0].getAttribute("aria-setsize"));
    const box = archive.parentElement as HTMLElement;
    const top = Math.min(box.scrollTop, Math.max(0, count * ROW_HEIGHT - VIEWPORT));
    const flow = rows.filter((o) => o.style.position !== "absolute").map(pos);
    expect(flow).toContain(Math.floor(top / ROW_HEIGHT) + 1);
    // The new mailbox opens on its first row, shown at the top.
    expect(pos(archive.querySelector('[data-cursor="true"]'))).toBe(1);
    expect(box.scrollTop).toBe(0);
  });

  it("keeps the selection and the scroll position across a refetch of the list", async () => {
    const { user } = await bigApp();
    await user.keyboard("G");
    await user.keyboard("k".repeat(5));
    await waitFor(() => expect(pos(cursorRow())).toBe(N - 5));
    const top = scrollBox().scrollTop;
    const lists = mock.calls.filter((c) => c.cmd === "list_messages").length;
    act(() => emitEnvelope("state.invalidate", { resource: "mailbox:work/inbox", scope: {} }));
    await waitFor(() => expect(mock.calls.filter((c) => c.cmd === "list_messages").length).toBeGreaterThan(lists));
    await waitFor(() => expect(pos(cursorRow())).toBe(N - 5));
    expect(cursorRow()).toHaveAccessibleName(new RegExp(`Message ${N - 5},`));
    expect(scrollBox().scrollTop).toBe(top);
    expect(document.activeElement).toBe(cursorRow());
  });
});
