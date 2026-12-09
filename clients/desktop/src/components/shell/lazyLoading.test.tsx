import { screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { mock, simulateConfigAbsent } from "@/test/tauri-mock";

// The views, the setup screen and a dialog with no `onOpenChange`, opened
// before the idle preload has loaded them (components/shell/lazy.tsx). Each
// gate holds its module from the start, as a slow first load would, until its
// test opens it; a module loads once per file, so each gate serves one test.
const gates = vi.hoisted(() => {
  const gate = () => {
    let open = () => {};
    const opened = new Promise<void>((resolve) => (open = resolve));
    return { opened, open: () => open(), loaded: false };
  };
  return { calendar: gate(), outbox: gate(), note: gate(), setup: gate() };
});
type Gate = (typeof gates)["calendar"];
const held = async (gate: Gate, load: () => Promise<unknown>) => {
  await gate.opened;
  const module = await load();
  gate.loaded = true;
  return module;
};
vi.mock("@/components/calendar/CalendarView", (importOriginal) => held(gates.calendar, importOriginal));
vi.mock("@/components/outbox/OutboxView", (importOriginal) => held(gates.outbox, importOriginal));
vi.mock("@/components/notes/NotePromptDialog", (importOriginal) => held(gates.note, importOriginal));
vi.mock("@/components/screens/SetupScreen", (importOriginal) => held(gates.setup, importOriginal));

/** The held module is transformed only once its gate opens: slow on a loaded machine. */
const SLOW = { timeout: 10_000 };

/** Whether a lazy component holds the keys: a fresh key never reaches the document. */
function holding(): boolean {
  let reached = false;
  const seen = () => (reached = true);
  document.addEventListener("keydown", seen);
  document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "F24", bubbles: true, cancelable: true }));
  document.removeEventListener("keydown", seen);
  return !reached;
}

describe("what opens before its chunk has loaded", () => {
  it("shows the connecting screen until the setup screen loads, never an empty frame", async () => {
    renderApp(1400, simulateConfigAbsent);
    // The shell counts too: it shows between the bootstrap and the config's
    // first read, before the app knows the config is absent.
    const shown = () =>
      /Connecting to the mailypoppins daemon|Set up mailypoppins/.test(document.body.textContent ?? "") ||
      document.querySelector("[data-panes]") !== null;
    let blank = !shown();
    const observer = new MutationObserver(() => (blank ||= !shown()));
    observer.observe(document.body, { subtree: true, childList: true, characterData: true });
    try {
      // Booted on a daemon with no config: the setup screen waits for its chunk.
      await waitFor(() => expect(holding()).toBe(true), SLOW);
      expect(screen.getByText(/Connecting to the mailypoppins daemon/)).toBeInTheDocument();
      gates.setup.open();
      expect(await screen.findByRole("heading", { name: "Set up mailypoppins" }, SLOW)).toBeInTheDocument();
      expect(blank).toBe(false);
    } finally {
      observer.disconnect();
    }
  });

  it("opens a view by its key with the loading pane at once, then the view, the focus moving into it", async () => {
    const { user } = renderApp();
    const list = await shellReady({ chunks: false });
    within(list).getAllByRole("option")[0].focus();

    await user.keyboard(" a");
    // The key's own commit shows the loading pane, not an empty one.
    expect(screen.getByLabelText("Loading the calendar")).toHaveAttribute("aria-busy", "true");
    gates.calendar.open();
    const region = await screen.findByRole("region", { name: "Calendar" }, SLOW);
    expect(screen.queryByLabelText("Loading the calendar")).toBeNull();
    // The view loaded after the focus was asked of it: it moves in once it is there.
    await waitFor(() => expect(region.contains(document.activeElement)).toBe(true), SLOW);
  });

  it("opens the outbox by its key with the loading pane at once, the focus moving into it once loaded", async () => {
    const { user } = renderApp();
    const list = await shellReady({ chunks: false });
    within(list).getAllByRole("option")[0].focus();

    await user.keyboard("go");
    expect(screen.getByLabelText("Loading the outbox")).toHaveAttribute("aria-busy", "true");
    gates.outbox.open();
    const region = await screen.findByRole("region", { name: "Outbox of work" }, SLOW);
    await waitFor(() => expect(region.contains(document.activeElement)).toBe(true), SLOW);
  });

  it("hands an Escape typed while a dialog with no onOpenChange loads to the dialog, which closes", async () => {
    const { user } = renderApp();
    await shellReady({ chunks: false });
    await user.keyboard("j");
    await screen.findByRole("toolbar", { name: "Message actions" });

    await user.keyboard("n");
    // The prompt opens once the daemon's presets arrive, then waits for its chunk.
    await waitFor(() => expect(holding()).toBe(true), SLOW);
    await user.keyboard("{Escape}");
    gates.note.open();
    await waitFor(() => expect(gates.note.loaded).toBe(true), SLOW);
    // The loaded prompt receives the Escape and closes; nothing is saved.
    await waitFor(() => expect(holding()).toBe(false), SLOW);
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Note" })).toBeNull(), SLOW);
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(screen.queryByRole("dialog", { name: "Note" })).toBeNull();
    expect(mock.calls.filter((c) => c.cmd === "note_set")).toEqual([]);
  });
});
