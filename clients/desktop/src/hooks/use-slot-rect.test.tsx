import { createContext, useContext, useState } from "react";
import { act, render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useSlotRect, type Rect } from "@/hooks/use-slot-rect";

const Tick = createContext(0);

function slotAt(rect: Rect): HTMLElement {
  const el = document.createElement("div");
  el.getBoundingClientRect = () => ({ ...rect, x: rect.left, y: rect.top, right: rect.left + rect.width, bottom: rect.top + rect.height, toJSON: () => rect });
  return el;
}

describe("useSlotRect", () => {
  // A host measures its slot again after every store change it renders on,
  // and while a pane shows after every other one too (`Remeasure`). An
  // unchanged rectangle must not schedule a render of its own: that was one
  // more commit after each store change.
  it("renders a context consumer once per change while the slot stays put", () => {
    const slot = slotAt({ left: 10, top: 20, width: 300, height: 200 });
    const seen: (Rect | null)[] = [];
    function Host() {
      useContext(Tick);
      seen.push(useSlotRect(slot)[0]);
      return null;
    }
    let bump = () => {};
    function Root() {
      const [n, setN] = useState(0);
      bump = () => setN((x) => x + 1);
      return (
        <Tick.Provider value={n}>
          <Host />
        </Tick.Provider>
      );
    }
    render(<Root />);
    expect(seen[seen.length - 1]).toEqual({ left: 10, top: 20, width: 300, height: 200 });
    const settled = seen.length;
    for (let i = 0; i < 3; i++) act(() => bump());
    expect(seen.length - settled).toBe(3);
  });

  it("follows the slot when it moves", () => {
    let at: Rect = { left: 0, top: 0, width: 100, height: 50 };
    const slot = document.createElement("div");
    slot.getBoundingClientRect = () => ({ ...at, x: at.left, y: at.top, right: at.left + at.width, bottom: at.top + at.height, toJSON: () => at });
    const seen: (Rect | null)[] = [];
    let bump = () => {};
    function Host() {
      const [, setN] = useState(0);
      bump = () => setN((x) => x + 1);
      seen.push(useSlotRect(slot)[0]);
      return null;
    }
    render(<Host />);
    expect(seen[seen.length - 1]).toEqual({ left: 0, top: 0, width: 100, height: 50 });
    at = { left: 0, top: 24, width: 100, height: 26 };
    act(() => bump());
    expect(seen[seen.length - 1]).toEqual({ left: 0, top: 24, width: 100, height: 26 });
  });
});
