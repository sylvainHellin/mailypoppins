import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { lazyView, unloadedChunks } from "@/components/shell/lazy";

// The failure screens (components/shell/AppShell.tsx) load only when one
// shows: the idle preload, which loads every dialog's chunk, leaves them out,
// so a session that never loses the daemon never fetches them.
// Nor does it load the banners a session seldom shows (components/shell/Shell.tsx),
// which stay out of the first paint and load when one shows, holding no keys.
const imported = vi.hoisted(() => ({ daemon: false, version: false, reminder: false, config: false }));
vi.mock("@/components/reminders/ReminderBanner", async (importOriginal) => {
  imported.reminder = true;
  return importOriginal();
});
vi.mock("@/components/settings/ConfigProblemBanner", async (importOriginal) => {
  imported.config = true;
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

describe("the failure screens and the seldom-shown banners", () => {
  it("are not loaded by the idle preload", async () => {
    renderApp();
    await shellReady({ chunks: false });
    await waitFor(() => expect(unloadedChunks()).toBe(0));
    expect(imported).toEqual({ daemon: false, version: false, reminder: false, config: false });
  });
});

describe("a lazy view that holds no keys", () => {
  it("lets the keys typed while it loads reach their handlers at once", async () => {
    let arrive: (c: () => ReactNode) => void = () => undefined;
    const Banner = lazyView(() => new Promise<() => ReactNode>((resolve) => (arrive = resolve)), null, { preload: false, holdsKeys: false });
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
