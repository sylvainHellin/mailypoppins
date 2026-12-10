import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Sidebar, SidebarContent, SidebarMenu, SidebarMenuButton, SidebarMenuItem, SidebarProvider } from "@/components/ui/sidebar";
import { TooltipProvider } from "@/components/ui/tooltip-provider";
import { tooltipLayer } from "@/components/ui/tooltip-layer";
import { preloadLazy } from "@/components/shell/lazy";
import { setWidth } from "@/test/setup";

// The sidebar's tooltips (components/ui/tooltip.tsx) load on demand. The
// chunk is gated here: each test opens or fails the gate of the load it
// starts, so a hover, a focus or a click can land while it still loads.
const gate = vi.hoisted(() => {
  type Gate = { promise: Promise<void>; open: () => void; fail: () => void };
  const make = (): Gate => {
    let open!: () => void;
    let fail!: () => void;
    const promise = new Promise<void>((resolve, reject) => {
      open = resolve;
      fail = () => reject(new Error("chunk failed"));
    });
    return { promise, open, fail };
  };
  const state = { current: make(), loads: 0, fresh: () => (state.current = make()) };
  return state;
});

vi.mock("@/components/ui/tooltip-layer", async () => {
  const { lazyModule } = await import("@/components/shell/lazy");
  return {
    tooltipLayer: lazyModule(async () => {
      gate.loads++;
      await gate.current.promise;
      return import("@/components/ui/tooltip");
    }),
  };
});

const INBOX = "Inbox (3 unread of 9)";
const SENT = "Sent (0 unread of 4)";

function Rail({ onInbox = () => undefined, disabled = false }: { onInbox?: () => void; disabled?: boolean }) {
  return (
    <TooltipProvider>
      <SidebarProvider open={false}>
        <Sidebar variant="inset" collapsible="icon">
          <SidebarContent>
            <SidebarMenu>
              <SidebarMenuItem>
                <SidebarMenuButton tooltip={INBOX} aria-label="Inbox, 3 unread of 9" tabIndex={0} data-mailbox="work/inbox" onClick={onInbox}>
                  <span>Inbox</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
              <SidebarMenuItem>
                <SidebarMenuButton tooltip={SENT} aria-label="Sent, 0 unread of 4" tabIndex={0} disabled={disabled}>
                  <span>Sent</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            </SidebarMenu>
          </SidebarContent>
        </Sidebar>
      </SidebarProvider>
    </TooltipProvider>
  );
}

const inbox = () => screen.getByRole("button", { name: "Inbox, 3 unread of 9" });
const sent = () => screen.getByRole("button", { name: "Sent, 0 unread of 4" });
const tip = (text: string) => screen.queryByText(text, { selector: "[data-slot=tooltip-content]" });
/**
 * The sidebar's elements, each with its attributes in name order, without
 * those that only mark a tooltip's trigger (its id, and whether it is one
 * or a disabled one).
 */
const TRIGGER_ONLY = new Set(["id", "data-base-ui-tooltip-trigger", "data-trigger-disabled"]);
function layoutOf(root: Element): string {
  const attributes = [...root.attributes]
    .filter((a) => !TRIGGER_ONLY.has(a.name))
    .map((a) => `${a.name}="${a.value}"`)
    .sort();
  const children = [...root.childNodes].map((n) => (n instanceof Element ? layoutOf(n) : (n.textContent ?? "")));
  return `<${root.tagName} ${attributes.join(" ")}>${children.join("")}</${root.tagName}>`;
}

/**
 * A mouse press as Chrome delivers it (checked in headless Chromium, see
 * the findings of the perf campaign's unit F7): the release goes to the
 * Inbox button now in the DOM, and the click follows only when that is the
 * node that took the press.
 */
function pointerPress(target: HTMLElement, pointerType = "mouse") {
  fireEvent.pointerDown(target, { pointerType, button: 0, buttons: 1 });
  fireEvent.mouseDown(target, { button: 0, buttons: 1 });
  return {
    release: () => {
      const now = inbox();
      fireEvent.pointerUp(now, { pointerType, button: 0, buttons: 0 });
      fireEvent.mouseUp(now, { button: 0, buttons: 0 });
      if (now === target) fireEvent.click(now, { button: 0 });
    },
  };
}

/** A Space press on the focused button: its keyup clicks only the node that took the keydown. */
function spacePress() {
  const target = document.activeElement as HTMLElement;
  fireEvent.keyDown(target, { key: " ", code: "Space" });
  return {
    release: () => {
      const now = document.activeElement as HTMLElement;
      fireEvent.keyUp(now, { key: " ", code: "Space" });
      if (now === target) fireEvent.click(now);
    },
  };
}

/** An Enter press on the focused button: its keydown clicks the node that took it. */
function enterPress() {
  const target = document.activeElement as HTMLElement;
  fireEvent.keyDown(target, { key: "Enter", code: "Enter" });
  fireEvent.click(target);
  return {
    release: () => {
      fireEvent.keyUp(document.activeElement as HTMLElement, { key: "Enter", code: "Enter" });
    },
  };
}

/** Let the gated chunk through and wait for the module to load. */
async function arrive() {
  await act(async () => {
    gate.current.open();
    await tooltipLayer.load();
  });
}

/**
 * Let the gated chunk through and run `gap` once the module has loaded and
 * every button has asked React for it, but before React has applied it: the
 * act scope holds React's work until it ends, as a browser task queued
 * before React's render would.
 */
async function arriveWith(gap: () => void) {
  await act(async () => {
    gate.current.open();
    await tooltipLayer.load();
    expect(document.querySelector("[data-base-ui-tooltip-trigger]")).toBeNull();
    gap();
  });
}

/** Run the timers already set, such as the swap a press's end schedules. */
async function settle() {
  await act(async () => {
    await new Promise((resolve) => window.setTimeout(resolve, 0));
  });
}

beforeEach(() => {
  setWidth(1100);
  tooltipLayer.forget();
  gate.fresh();
  gate.loads = 0;
});

afterEach(() => {
  setWidth(1400);
});

describe("sidebar tooltips loading on demand", () => {
  it("draws the rail without the tooltip layer, its names and disabled state already there, and the same markup once it arrives", async () => {
    const { container } = render(<Rail disabled />);
    expect(container.querySelector("[data-base-ui-tooltip-trigger]")).toBeNull();
    expect(inbox()).toBeEnabled();
    expect(sent()).toBeDisabled();
    const before = layoutOf(container);
    expect(gate.loads).toBe(0);

    await act(async () => {
      void preloadLazy();
    });
    await arrive();
    await waitFor(() => expect(container.querySelector("[data-base-ui-tooltip-trigger]")).not.toBeNull());
    expect(layoutOf(container)).toBe(before);
    expect(inbox()).toBeEnabled();
    expect(sent()).toBeDisabled();
  });

  it("opens the tooltip a hover asked for while the layer loaded, and closes it when the pointer leaves", async () => {
    const user = userEvent.setup();
    render(<Rail />);
    await user.hover(inbox());
    expect(gate.loads).toBe(1);
    expect(tip(INBOX)).toBeNull();

    await arrive();
    await waitFor(() => expect(tip(INBOX)).not.toBeNull());
    expect(inbox()).toHaveAttribute("data-popup-open");

    // user-event keeps its pointer on the button the swap replaced; a
    // browser sends the leave to the one under the pointer, the new one.
    fireEvent.pointerLeave(inbox());
    fireEvent.mouseLeave(inbox());
    await waitFor(() => expect(tip(INBOX)).toBeNull());
    // The next hover goes through the tooltip's own trigger.
    await user.hover(sent());
    await waitFor(() => expect(tip(SENT)).not.toBeNull());
  });

  it("keeps the keyboard focus on the button it reached while the layer loaded, opens its tooltip and closes it on Escape", async () => {
    const user = userEvent.setup();
    render(<Rail />);
    await user.tab();
    expect(document.activeElement).toBe(inbox());
    expect(gate.loads).toBe(1);

    await arrive();
    await waitFor(() => expect(tip(INBOX)).not.toBeNull());
    expect(document.activeElement).toBe(inbox());
    expect(document.activeElement).toHaveAttribute("data-mailbox", "work/inbox");

    await user.keyboard("{Escape}");
    await waitFor(() => expect(tip(INBOX)).toBeNull());
    expect(document.activeElement).toBe(inbox());
    // Tab goes on to the next button, whose tooltip opens on its focus.
    await user.tab();
    expect(document.activeElement).toBe(sent());
    await waitFor(() => expect(tip(SENT)).not.toBeNull());
  });

  it("keeps the focus where it was when the idle preload swaps the buttons", async () => {
    render(<Rail />);
    act(() => sent().focus());
    await act(async () => {
      void preloadLazy();
    });
    await arrive();
    await waitFor(() => expect(sent()).toHaveAttribute("data-base-ui-tooltip-trigger"));
    expect(document.activeElement).toBe(sent());
  });

  it("acts on a click while the layer loads", async () => {
    const onInbox = vi.fn();
    const user = userEvent.setup();
    render(<Rail onInbox={onInbox} />);
    await user.click(inbox());
    expect(onInbox).toHaveBeenCalledTimes(1);
    await arrive();
    await user.click(inbox());
    expect(onInbox).toHaveBeenCalledTimes(2);
  });

  it("acts once on a pointer press that spans the layer's arrival, then swaps in the tooltip", async () => {
    const onInbox = vi.fn();
    const user = userEvent.setup();
    render(<Rail onInbox={onInbox} />);
    await user.hover(inbox());
    const press = pointerPress(inbox());
    await arrive();
    press.release();
    expect(onInbox).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger"));
    expect(onInbox).toHaveBeenCalledTimes(1);
  });

  it("acts once on a Space press that spans the layer's arrival, and keeps the focus on the button", async () => {
    const onInbox = vi.fn();
    const user = userEvent.setup();
    render(<Rail onInbox={onInbox} />);
    await user.tab();
    expect(document.activeElement).toBe(inbox());
    const press = spacePress();
    await arrive();
    press.release();
    expect(onInbox).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger"));
    expect(onInbox).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(inbox());
  });

  it.each([
    ["is cancelled", () => fireEvent.pointerCancel(inbox(), { pointerType: "mouse" })],
    ["is released outside the button", () => fireEvent.pointerUp(document.body, { pointerType: "mouse", button: 0, buttons: 0 })],
    ["is released outside the window, seen by the next move", () => fireEvent.pointerMove(document.body, { pointerType: "mouse", buttons: 0 })],
    ["loses the window", () => fireEvent.blur(window)],
  ])("applies the layer once a press that spanned its arrival %s, and the tooltip opens on the next hover", async (_how, end) => {
    const onInbox = vi.fn();
    const user = userEvent.setup();
    render(<Rail onInbox={onInbox} />);
    await user.hover(inbox());
    pointerPress(inbox());
    await arrive();
    end();
    await waitFor(() => expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger"));
    expect(onInbox).not.toHaveBeenCalled();
    fireEvent.pointerLeave(inbox());
    fireEvent.mouseLeave(inbox());
    await user.hover(sent());
    await waitFor(() => expect(tip(SENT)).not.toBeNull());
  });

  // The gap: the module has loaded and each button has asked React for it,
  // but React has not applied it yet. A press that starts there lands on
  // the old node, as one that starts before the arrival does.
  it.each(["mouse", "touch", "pen"])(
    "acts once on a %s press that starts after the layer arrived and before React applied it, keeping the focus the press gave",
    async (pointerType) => {
      const onInbox = vi.fn();
      render(<Rail onInbox={onInbox} />);
      act(() => {
        void tooltipLayer.load().catch(() => undefined);
      });
      let press!: ReturnType<typeof pointerPress>;
      await arriveWith(() => {
        press = pointerPress(inbox(), pointerType);
        // A browser focuses the button the press went down on.
        inbox().focus();
      });
      press.release();
      expect(onInbox).toHaveBeenCalledTimes(1);
      await settle();
      expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger");
      expect(onInbox).toHaveBeenCalledTimes(1);
      expect(document.activeElement).toBe(inbox());
    }
  );

  it("acts once on a Space press that starts after the layer arrived and before React applied it, and keeps the focus", async () => {
    const onInbox = vi.fn();
    const user = userEvent.setup();
    render(<Rail onInbox={onInbox} />);
    await user.tab();
    let press!: ReturnType<typeof spacePress>;
    await arriveWith(() => {
      press = spacePress();
    });
    press.release();
    expect(onInbox).toHaveBeenCalledTimes(1);
    await settle();
    expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger");
    expect(onInbox).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(inbox());
  });

  it("acts once on an Enter press that starts after the layer arrived and before React applied it, and keeps the focus", async () => {
    const onInbox = vi.fn();
    const user = userEvent.setup();
    render(<Rail onInbox={onInbox} />);
    await user.tab();
    let press!: ReturnType<typeof enterPress>;
    await arriveWith(() => {
      press = enterPress();
    });
    // Enter clicks on keydown, on the old node, so the click never depended
    // on the hold; what this guards is that the button stays put while
    // Enter is down.
    expect(inbox()).not.toHaveAttribute("data-base-ui-tooltip-trigger");
    expect(document.activeElement).toBe(inbox());
    press.release();
    await settle();
    expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger");
    expect(onInbox).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(inbox());
  });

  it("keeps the focus that reached a button after the layer arrived and before React applied it", async () => {
    render(<Rail />);
    act(() => {
      void tooltipLayer.load().catch(() => undefined);
    });
    await arriveWith(() => sent().focus());
    await waitFor(() => expect(sent()).toHaveAttribute("data-base-ui-tooltip-trigger"));
    expect(document.activeElement).toBe(sent());
  });

  // Documents behaviour that never depended on the fix: the new node is a plain trigger with the same handlers.
  it("acts once on a press that starts right after React applied the layer", async () => {
    const onInbox = vi.fn();
    render(<Rail onInbox={onInbox} />);
    act(() => {
      void tooltipLayer.load().catch(() => undefined);
    });
    await arrive();
    expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger");
    pointerPress(inbox()).release();
    expect(onInbox).toHaveBeenCalledTimes(1);
  });

  it("acts on each of two presses when the second starts before the held layer is applied", async () => {
    const onInbox = vi.fn();
    render(<Rail onInbox={onInbox} />);
    act(() => {
      void tooltipLayer.load().catch(() => undefined);
    });
    let press!: ReturnType<typeof pointerPress>;
    await arriveWith(() => {
      press = pointerPress(inbox());
    });
    press.release();
    pointerPress(inbox()).release();
    expect(onInbox).toHaveBeenCalledTimes(2);
    await settle();
    expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger");
    pointerPress(inbox()).release();
    expect(onInbox).toHaveBeenCalledTimes(3);
  });

  it("keeps a second press held while the first press's lift comes due, and acts on both", async () => {
    const onInbox = vi.fn();
    render(<Rail onInbox={onInbox} />);
    act(() => {
      void tooltipLayer.load().catch(() => undefined);
    });
    pointerPress(inbox()).release();
    const second = pointerPress(inbox());
    // The first press's lift would fire here, with the second still down.
    await settle();
    await arrive();
    second.release();
    expect(onInbox).toHaveBeenCalledTimes(2);
    await settle();
    expect(inbox()).toHaveAttribute("data-base-ui-tooltip-trigger");
  });

  it("leaves no listener behind when the button unmounts during a press", async () => {
    const user = userEvent.setup();
    const { unmount } = render(<Rail />);
    await user.hover(inbox());
    act(() => inbox().focus());
    const added = vi.spyOn(window, "addEventListener");
    const removed = vi.spyOn(window, "removeEventListener");
    pointerPress(inbox());
    spacePress();
    await arrive();
    unmount();
    const key = (c: unknown[]) => `${String(c[0])}|${String(c[2] === true || (c[2] as { capture?: boolean } | undefined)?.capture === true)}`;
    const left = added.mock.calls.filter((a) => !removed.mock.calls.some((r) => key(r) === key(a) && r[1] === a[1]));
    added.mockRestore();
    removed.mockRestore();
    expect(left.map(key)).toEqual([]);
  });

  it("stays usable when the load fails and loads again on the next hover", async () => {
    const onInbox = vi.fn();
    const user = userEvent.setup();
    render(<Rail onInbox={onInbox} />);
    await user.hover(inbox());
    expect(gate.loads).toBe(1);
    const failed = gate.current;
    gate.fresh();
    await act(async () => {
      failed.fail();
      await failed.promise.catch(() => undefined);
    });
    expect(tip(INBOX)).toBeNull();
    fireEvent.click(inbox());
    expect(onInbox).toHaveBeenCalledTimes(1);

    await user.unhover(inbox());
    await user.hover(inbox());
    expect(gate.loads).toBe(2);
    await arrive();
    await waitFor(() => expect(tip(INBOX)).not.toBeNull());
  });
});
