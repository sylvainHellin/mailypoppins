// The reader toolbar's Copy menu loads after the first paint with the rare
// views' chunk (ReaderToolbar.tsx), and its trigger is drawn by a stand-in
// until then: the stand-in must look like the trigger it gives way to, and
// the menu, whose handler the toolbar keeps across moves, must copy from the
// message shown now, not from the one shown when the toolbar mounted.

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import App from "@/App";
import { shellReady } from "@/test/render";
import { flatState } from "@/test/prefs";
import { setWidth } from "@/test/setup";
import { resetMock } from "@/test/tauri-mock";

// The rare views' chunk arrives when a test opens the gate, so the stand-in
// can be read before it gives way.
const gate = vi.hoisted(() => {
  let open = () => {};
  const opened = new Promise<void>((r) => (open = r));
  return { opened, open: () => open() };
});
vi.mock("@/components/shell/rareViews", async (importOriginal) => {
  await gate.opened;
  return importOriginal();
});

const reader = () => screen.getByRole("complementary", { name: "Reader" });
const toolbar = () => within(reader()).getByRole("toolbar", { name: "Message actions" });
const copyTrigger = () => within(toolbar()).getByRole("button", { name: "Copy" });
const shownSubject = () => within(reader()).getByRole("article").getAttribute("aria-label") ?? "";

/** The app on the flat inbox, the reader showing its first message; `chunks`: once the lazy chunks have loaded. */
async function onTheFirstMessage(chunks = true) {
  resetMock();
  setWidth(1400);
  const user = userEvent.setup();
  render(<App initial={flatState()} />);
  await shellReady({ chunks });
  await user.keyboard("j");
  await waitFor(() => expect(toolbar()).toBeInTheDocument());
  await waitFor(() => expect(shownSubject()).not.toBe(""));
  return { user };
}

/** The markup of an element and its descendants, the ids the menu generates left out. */
function markup(el: Element): string {
  const copy = el.cloneNode(true) as Element;
  for (const node of [copy, ...copy.querySelectorAll("*")]) node.removeAttribute("id");
  return copy.outerHTML;
}

describe("the reader's Copy menu", () => {
  it("is drawn before its chunk loads by a stand-in with the trigger's own markup", async () => {
    await onTheFirstMessage(false);
    const standIn = copyTrigger();
    const before = markup(standIn);
    gate.open();
    await waitFor(() => expect(copyTrigger()).not.toBe(standIn));
    expect(markup(copyTrigger())).toBe(before);
  });

  it("copies the subject of the message shown after a move, not the one shown before", async () => {
    gate.open();
    const { user } = await onTheFirstMessage();
    // After `userEvent.setup()`, which puts its own clipboard in place.
    const writeText = vi.fn(async (_: string) => {});
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    const first = shownSubject();
    await user.keyboard("j");
    await waitFor(() => expect(shownSubject()).not.toBe(first));
    const second = shownSubject();
    await user.click(copyTrigger());
    await user.click(await screen.findByRole("menuitem", { name: "Copy subject" }));
    await waitFor(() => expect(writeText).toHaveBeenCalled());
    expect(writeText.mock.calls.map((c) => c[0])).toEqual([second]);
  });
});
