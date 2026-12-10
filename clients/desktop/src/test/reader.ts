// Shared by the reader's follow and frame tests: the reader's parts, the
// requests it made, and keys pressed the way a person presses them.

import { act, screen, waitFor, within } from "@testing-library/react";
import { expect } from "vitest";
import type { renderApp } from "@/test/render";
import { mock } from "@/test/tauri-mock";

export type User = ReturnType<typeof renderApp>["user"];

export const reader = () => screen.getByRole("complementary", { name: "Reader" });
export const scroller = () => document.getElementById("mp-reader-scroll")!;
export const article = () => within(reader()).queryByRole("article");
export const selectedRow = () => document.querySelector('[role="option"][aria-selected="true"]');
export const frame = () => reader().querySelector<HTMLIFrameElement>('iframe[data-slot="reader-frame"]');
export const calls = (cmd: string, from = 0) => mock.calls.slice(from).filter((c) => c.cmd === cmd).length;
export const metaCalls = (from = 0) => calls("message_html_meta", from);
export const readerCalls = (from = 0) => metaCalls(from) + calls("note_get", from);

/** Wait until the reader shows the selected row's message, its headers loaded. */
export async function shown(): Promise<string> {
  let label = "";
  await waitFor(() => {
    const a = article();
    expect(a).not.toBeNull();
    expect(scroller().getAttribute("aria-busy")).toBe("false");
    label = a!.getAttribute("aria-label") ?? "";
    expect(label).not.toBe("");
    expect(selectedRow()?.textContent ?? "").toContain(label);
  });
  return label;
}

/** Let idle work (a read ahead) run. */
export async function idle(ms = 250) {
  await act(async () => {
    await new Promise((r) => setTimeout(r, ms));
  });
}

/** One key, the reader settled on the selection after it, and the pause a person leaves before the next. */
export async function press(user: User, key: string): Promise<string> {
  await user.keyboard(key);
  const label = await shown();
  await idle();
  return label;
}
