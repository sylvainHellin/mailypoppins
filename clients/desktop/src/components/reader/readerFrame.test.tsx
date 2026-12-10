// One reader frame reused from message to message, carrying nothing of one
// message into the next: its sandbox and attributes as they were, the last
// message hidden until the next one loaded, and the reader back at the top.

import { fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { frame, press, reader, scroller } from "@/test/reader";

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
