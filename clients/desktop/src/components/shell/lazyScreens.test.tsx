import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { lazyView, unloadedChunks } from "@/components/shell/lazy";

// The failure screens (components/shell/AppShell.tsx), the reminder banner
// (components/shell/Shell.tsx) and the reader's Copy menu with the dropdown
// menu it is the only first-screen user of stay out of the first paint, in
// the chunk of the setup screen (rareViews.ts): none of rareViews,
// DaemonUnavailableScreen, VersionMismatchScreen, ReminderBanner and
// ui/dropdown-menu is imported before the app renders. The idle preload then
// fetches that one chunk, with all of them in it, so they add no file and no
// preload link of their own to the page.
const imported = vi.hoisted(() => ({ rare: false, daemon: false, version: false, reminder: false, menu: false }));
vi.mock("@/components/shell/rareViews", async (importOriginal) => {
  imported.rare = true;
  return importOriginal();
});
vi.mock("@/components/reminders/ReminderBanner", async (importOriginal) => {
  imported.reminder = true;
  return importOriginal();
});
vi.mock("@/components/ui/dropdown-menu", async (importOriginal) => {
  imported.menu = true;
  return importOriginal();
});
vi.mock("@/components/screens/DaemonUnavailableScreen", async (importOriginal) => {
  imported.daemon = true;
  return importOriginal();
});
vi.mock("@/components/screens/VersionMismatchScreen", async (importOriginal) => {
  imported.version = true;
  return importOriginal();
});

describe("the failure screens, the reminder banner and the Copy menu", () => {
  it("stay out of the first paint and are loaded by the idle preload with the setup screen's chunk", async () => {
    // The app's static imports have all run by now (test/render imports App).
    expect(imported).toEqual({ rare: false, daemon: false, version: false, reminder: false, menu: false });
    renderApp();
    await shellReady({ chunks: false });
    // The idle preload fetches every chunk, which on a loaded machine takes
    // longer than waitFor's default second (as in lazyLoading.test.tsx).
    await waitFor(() => expect(unloadedChunks()).toBe(0), { timeout: 10_000 });
    expect(imported).toEqual({ rare: true, daemon: true, version: true, reminder: true, menu: true });
  });
});

describe("a lazy view that holds no keys", () => {
  it("lets the keys typed while it loads reach their handlers at once", async () => {
    let arrive: (c: () => ReactNode) => void = () => undefined;
    const Banner = lazyView(() => new Promise<() => ReactNode>((resolve) => (arrive = resolve)), null, false);
    const keys: string[] = [];
    const onKey = (e: KeyboardEvent) => keys.push(e.key);
    window.addEventListener("keydown", onKey);
    try {
      render(<Banner />);
      fireEvent.keyDown(document.body, { key: "j" });
      expect(keys).toEqual(["j"]);
      await act(async () => arrive(() => <p>banner</p>));
      expect(screen.getByText("banner")).toBeInTheDocument();
    } finally {
      window.removeEventListener("keydown", onKey);
    }
  });
});
