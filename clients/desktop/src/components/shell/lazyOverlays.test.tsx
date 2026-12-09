import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { unloadedChunks } from "@/components/shell/lazy";

// The dialogs load on demand (components/shell/lazy.tsx). A gate holds a
// dialog's module until the test opens it, as a slow first load would: set
// before the app renders, it holds the import the shell starts, and an eager
// import, made when this file loads, is never held.
const gates = vi.hoisted(() => {
  const gate = () => {
    let open = () => {};
    const loaded = new Promise<void>((resolve) => (open = resolve));
    return { held: false, loaded, open: () => open() };
  };
  return { palette: gate(), help: gate() };
});
vi.mock("@/components/palette/CommandPalette", async (importOriginal) => {
  if (gates.palette.held) await gates.palette.loaded;
  return importOriginal();
});
vi.mock("@/components/palette/KeyHelp", async (importOriginal) => {
  if (gates.help.held) await gates.help.loaded;
  return importOriginal();
});

describe("the dialogs that load on demand", () => {
  it("keeps the keys typed while the palette loads and hands them to it, Enter included", async () => {
    // The idle preload starts both imports here; the next test opens Keys.
    gates.palette.held = true;
    gates.help.held = true;
    const { user } = renderApp();
    const list = await shellReady({ chunks: false });
    const rows = within(list).getAllByRole("option").length;
    const focused = document.activeElement;

    await user.keyboard(":");
    await user.keyboard("Add account");
    gates.palette.open();

    // The held module is only transformed once the gate opens, and the replay
    // types one key per render, each filtering the palette: in jsdom on a
    // loaded machine either takes longer than the one-second default.
    const replay = { timeout: 10_000 };
    const dialog = await screen.findByRole("dialog", { name: "Command palette" }, replay);
    await waitFor(() => expect(within(dialog).getByRole("combobox")).toHaveValue("Add account"), replay);
    await waitFor(() => {
      const first = dialog.querySelector("[data-testid='palette-item']");
      expect(first).toHaveAttribute("data-label", "Add account");
      expect(first).toHaveAttribute("data-selected", "true");
    }, replay);
    // None of the letters reached the list or the row that had the focus.
    // The modal palette hides the list from the accessibility tree.
    expect(within(list).getAllByRole("option", { hidden: true })).toHaveLength(rows);
    expect(focused?.isConnected).toBe(true);

    await user.keyboard("{Enter}");
    expect(await screen.findByRole("dialog", { name: "Add account" })).toBeInTheDocument();
  });

  it("closes a dialog on an Escape typed while it loads, the focus left where it was", async () => {
    const { user } = renderApp();
    const list = await shellReady({ chunks: false });
    within(list).getAllByRole("option")[0].focus();
    const focused = document.activeElement;
    expect(focused).not.toBe(document.body);

    await user.keyboard("?");
    await user.keyboard("{Escape}");
    gates.help.open();
    // The module arrives after the Escape: the dialog stays closed.
    await new Promise((resolve) => setTimeout(resolve, 50));
    await waitFor(() => expect(unloadedChunks()).toBe(0));
    expect(screen.queryByRole("dialog", { name: "Keys" })).toBeNull();
    expect(document.activeElement).toBe(focused);

    // And the next `?` opens it, the focus returning to the row on Escape.
    await user.keyboard("?");
    expect(await screen.findByRole("dialog", { name: "Keys" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Keys" })).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(focused));
  });

  it("loads every lazy chunk once the app is idle, so a key opens its dialog in the same frame", async () => {
    renderApp();
    await shellReady({ chunks: false });
    // No key pressed: the idle preload alone loads them.
    await waitFor(() => expect(unloadedChunks()).toBe(0));
    fireEvent.keyDown(document.activeElement ?? document.body, { key: ":" });
    // fireEvent flushes React; no await: the palette is there in the commit of its key.
    expect(screen.getByRole("dialog", { name: "Command palette" })).toBeInTheDocument();
  });
});
