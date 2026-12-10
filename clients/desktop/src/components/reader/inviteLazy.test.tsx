import { act, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";

// The invitation card's chunk arrives only when the test opens the gate, as
// it does at start-up before the idle preload, or on a slow disk.
const gate = vi.hoisted(() => {
  let open = () => {};
  const opened = new Promise<void>((resolve) => (open = resolve));
  return { opened, open };
});
vi.mock("@/components/reader/InviteCard", async (importOriginal) => {
  await gate.opened;
  return importOriginal();
});

const reader = () => screen.getByRole("complementary", { name: "Reader" });
// The card in any of its states: loading its event, drawn, or saying it has none.
const CARD = '[aria-label="Loading the invitation"], [data-slot="invite-card"], [data-slot="invite-card-empty"]';

let observer: MutationObserver | null = null;
afterEach(() => observer?.disconnect());

describe("the invitation card's chunk", () => {
  it("is in before the reader shows an invitation, so the card never pushes a shown header and body down", async () => {
    const r = renderApp(1400);
    await shellReady({ chunks: false });
    // Shown: the message's article, its header and the body below it. Once
    // shown, the card must be there, or its arrival moves what is below the header.
    const moved: string[] = [];
    const check = () => {
      const article = document.querySelector('[aria-label="Reader"] [role="article"]');
      const label = article?.getAttribute("aria-label");
      if (label === "Invitation: Steering committee" && !article!.querySelector(CARD)) moved.push(label);
    };
    observer = new MutationObserver(check);
    observer.observe(document.body, { subtree: true, childList: true, attributes: true });
    // The inbox's last row is the steering committee's invitation.
    await r.user.keyboard("G");
    await act(() => new Promise((resolve) => setTimeout(resolve, 100)));
    check();
    expect(moved).toEqual([]);
    expect(within(reader()).getByLabelText("Loading message")).toBeInTheDocument();
    gate.open();
    expect(await within(reader()).findByRole("region", { name: "Invitation" })).toBeInTheDocument();
    await waitFor(() => expect(reader().querySelector('[role="article"]')).not.toBeNull());
    expect(moved).toEqual([]);
  });
});
