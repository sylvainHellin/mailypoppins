// One reader frame reused from message to message, carrying nothing of one
// message into the next: its sandbox and attributes as they were, the last
// message hidden until the next one loaded, the reader back at the top, and
// its `src` never set again, the navigation for which a browser adds a
// history entry that Back could take the frame to an earlier message by.
// jsdom keeps no frame history; the perf harness counts the entries in
// Chromium (`selection.history_growth`).

import { act, fireEvent, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { FRAME_FALLBACK_MS } from "@/app/readerPace";
import { renderApp, shellReady } from "@/test/render";
import { frame, press, reader, scroller, selectedRow } from "@/test/reader";

// jsdom navigates no frame by `location.replace` and keeps no frame history,
// so the replacements are recorded here: what a browser would have loaded.
const replaced = vi.hoisted(() => [] as { frame: HTMLIFrameElement; src: string }[]);
vi.mock("@/components/reader/frameNav", () => ({
  replaceFrameDocument: (frame: HTMLIFrameElement, src: string) => {
    replaced.push({ frame, src });
    return true;
  },
}));
beforeEach(() => {
  replaced.length = 0;
});

/** The document a frame was last told to load: its last replacement, else its `src`. */
function doc(f: HTMLIFrameElement): string | null {
  const mine = replaced.filter((r) => r.frame === f);
  const last = mine[mine.length - 1];
  return last ? last.src : f.getAttribute("src");
}

describe("the reader frame's history", () => {
  it("replaces the reused frame's document on each move and never sets its src again", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    const f = frame()!;
    const first = f.getAttribute("src");
    fireEvent.load(f);
    const docs: string[] = [];
    for (let i = 0; i < 3; i++) {
      const label = await press(user, "j");
      await waitFor(() => expect(doc(f)).not.toBe(docs.length > 0 ? docs[docs.length - 1] : first));
      expect(frame()).toBe(f);
      expect(f.getAttribute("title")).toBe(`Message body: ${label}`);
      docs.push(doc(f)!);
      fireEvent.load(f);
    }
    // The `src` a navigation would push a history entry for is never set
    // again: each move replaced the frame's document instead.
    expect(f.getAttribute("src")).toBe(first);
    expect(replaced).toEqual(docs.map((src) => ({ frame: f, src })));
    expect(new Set([first, ...docs]).size).toBe(4);
  });

  it("takes the frame back to the first message's document when the cursor returns to it", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    const f = frame()!;
    const first = f.getAttribute("src")!;
    fireEvent.load(f);
    await press(user, "j");
    await waitFor(() => expect(doc(f)).not.toBe(first));
    fireEvent.load(f);
    await press(user, "k");
    await waitFor(() => expect(doc(f)).toBe(first));
    expect(frame()).toBe(f);
    expect(replaced[replaced.length - 1]?.src).toBe(first);
  });
});

describe("the reader frame across messages", () => {
  it("is the same frame for the next message, hidden until that message loaded, its sandbox unchanged", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    const first = frame()!;
    const firstSrc = first.getAttribute("src");
    fireEvent.load(first);
    expect(first.classList.contains("invisible")).toBe(false);
    const label = await press(user, "j");
    const next = frame()!;
    expect(next).toBe(first);
    await waitFor(() => expect(doc(next)).not.toBe(firstSrc));
    expect(doc(next)).toMatch(/^mpmsg:\/\/localhost\/work\/\d+$/);
    expect(next.getAttribute("title")).toBe(`Message body: ${label}`);
    expect(next.getAttribute("sandbox")).toBe("allow-popups allow-scripts");
    expect(next.getAttribute("referrerpolicy")).toBe("no-referrer");
    expect(next).not.toHaveAttribute("srcdoc");
    // The last message's document stays hidden until the new one loaded.
    expect(next.classList.contains("invisible")).toBe(true);
    expect(reader().querySelector('[data-slot="reader-body-loading"]')).not.toBeNull();
    fireEvent.load(next);
    expect(next.classList.contains("invisible")).toBe(false);
  });

  it("a frame still loading is replaced by a new one, so its late load cannot show the next message", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    const first = frame()!;
    await press(user, "j");
    await waitFor(() => expect(frame()).not.toBe(first));
    const next = frame()!;
    fireEvent.load(first);
    expect(next.classList.contains("invisible")).toBe(true);
  });

  it("loads the next message in the frame that paints the cursor's move, not in the commit that moved it", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    fireEvent.load(frame()!);
    const before = doc(frame()!);
    const row = selectedRow();
    // The pause press() leaves read the next row ahead, so the move needs no read.
    const frames: FrameRequestCallback[] = [];
    const raf = vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => frames.push(cb));
    // Hold the fallback for a window that paints nothing, so only the frame
    // releases the load however long the keystroke takes on a busy machine.
    const later = globalThis.setTimeout;
    const timers = vi.spyOn(globalThis, "setTimeout").mockImplementation(((
      fn: () => void,
      ms?: number,
      ...args: unknown[]
    ) => (ms === FRAME_FALLBACK_MS ? later(() => {}, 0) : later(fn, ms, ...args))) as typeof setTimeout);
    try {
      await user.keyboard("j");
      await act(async () => {
        await new Promise((r) => setTimeout(r, 0));
      });
      expect(selectedRow()).not.toBe(row);
      expect(doc(frame()!)).toBe(before);
      // Read inside the frame's callbacks, before anything else runs: the
      // navigation must be requested before that frame paints.
      let inFrame: string | null = null;
      act(() => {
        for (const cb of frames.splice(0)) cb(performance.now());
        inFrame = doc(frame()!);
      });
      expect(inFrame).not.toBe(before);
      expect(doc(frame()!)).toBe(inFrame);
    } finally {
      timers.mockRestore();
      raf.mockRestore();
    }
  });

  it("shows a message in the task its document loaded in, so the next frame paints it", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    let shownInLoad = false;
    act(() => {
      frame()!.dispatchEvent(new Event("load"));
      shownInLoad = !frame()!.classList.contains("invisible");
    });
    expect(shownInLoad).toBe(true);
  });

  it("starts the next message at the top of the reader", async () => {
    const { user } = renderApp();
    await shellReady();
    await press(user, "j");
    fireEvent.load(frame()!);
    let top = 0;
    Object.defineProperty(scroller(), "scrollTop", { configurable: true, get: () => top, set: (v: number) => (top = v) });
    top = 240;
    await press(user, "j");
    expect(top).toBe(0);
  });
});
