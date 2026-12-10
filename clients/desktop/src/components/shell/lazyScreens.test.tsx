import { waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { unloadedChunks } from "@/components/shell/lazy";

// The failure screens (components/shell/AppShell.tsx) load only when one
// shows: the idle preload, which loads every dialog's chunk, leaves them out,
// so a session that never loses the daemon never fetches them.
const imported = vi.hoisted(() => ({ daemon: false, version: false }));
vi.mock("@/components/screens/DaemonUnavailableScreen", async (importOriginal) => {
  imported.daemon = true;
  return importOriginal();
});
vi.mock("@/components/screens/VersionMismatchScreen", async (importOriginal) => {
  imported.version = true;
  return importOriginal();
});

describe("the failure screens", () => {
  it("are not loaded by the idle preload", async () => {
    renderApp();
    await shellReady({ chunks: false });
    await waitFor(() => expect(unloadedChunks()).toBe(0));
    expect(imported).toEqual({ daemon: false, version: false });
  });
});
