import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { lazyView, unloadedChunks } from "@/components/shell/lazy";

// The failure screens (components/shell/AppShell.tsx) and the reminder banner
// (components/shell/Shell.tsx) stay out of the first paint, in the chunk of
// the setup screen (rareViews.ts): the idle preload fetches that one chunk,
// so they add no file and no preload link of their own to the page.
const imported = vi.hoisted(() => ({ rare: false, daemon: false, version: false, reminder: false }));
vi.mock("@/components/shell/rareViews", async (importOriginal) => {
  imported.rare = true;
  return importOriginal();
});
vi.mock("@/components/reminders/ReminderBanner", async (importOriginal) => {
  imported.reminder = true;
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

describe("the failure screens and the reminder banner", () => {
  it("are loaded by the idle preload with the setup screen's chunk", async () => {
    renderApp();
    await shellReady({ chunks: false });
    await waitFor(() => expect(unloadedChunks()).toBe(0));
    expect(imported).toEqual({ rare: true, daemon: true, version: true, reminder: true });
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
