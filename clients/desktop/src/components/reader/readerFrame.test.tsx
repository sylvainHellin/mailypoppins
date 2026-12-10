// One reader frame reused from message to message, carrying nothing of one
// message into the next: its sandbox and attributes as they were, the last
// message hidden until the next one loaded, and the reader back at the top.

import { act, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { FRAME_FALLBACK_MS } from "@/app/readerPace";
import { renderApp, shellReady } from "@/test/render";
import { frame, press, reader, scroller, selectedRow } from "@/test/reader";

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
    await waitFor(() => expect(next.getAttribute("src")).not.toBe(firstSrc));
    expect(next.getAttribute("src")).toMatch(/^mpmsg:\/\/localhost\/work\/\d+$/);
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
    const before = frame()!.getAttribute("src");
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
      expect(frame()!.getAttribute("src")).toBe(before);
      // Read inside the frame's callbacks, before anything else runs: the
      // navigation must be requested before that frame paints.
      let inFrame: string | null = null;
      act(() => {
        for (const cb of frames.splice(0)) cb(performance.now());
        inFrame = frame()!.getAttribute("src");
      });
      expect(inFrame).not.toBe(before);
      expect(frame()!.getAttribute("src")).toBe(inFrame);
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
