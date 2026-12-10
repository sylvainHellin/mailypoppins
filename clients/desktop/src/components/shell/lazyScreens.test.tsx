import { waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { unloadedChunks } from "@/components/shell/lazy";

// The failure screens (components/shell/AppShell.tsx) load only when one
// shows: the idle preload, which loads every dialog's chunk, leaves them out,
// so a session that never loses the daemon never fetches them.
// The banners a session seldom shows (components/shell/Shell.tsx) are left
// out of the first paint: the idle preload loads them, or the first one shown.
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

describe("the failure screens", () => {
  it("are not loaded by the idle preload, which loads the reminder and configuration banners", async () => {
    // Nothing the shell imports statically has loaded them.
    expect(imported).toEqual({ daemon: false, version: false, reminder: false, config: false });
    renderApp();
    await shellReady({ chunks: false });
    await waitFor(() => expect(unloadedChunks()).toBe(0));
    expect(imported).toEqual({ daemon: false, version: false, reminder: true, config: true });
  });
});
