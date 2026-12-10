// The rectangle of a slot a pane is laid over (`position: fixed`): the
// reader area's terminal slot and the agent panel's.

import { useEffect, useLayoutEffect, useRef, useState } from "react";

export type Rect = { left: number; top: number; width: number; height: number };

const sameRect = (a: Rect | null, b: Rect | null) =>
  a === b || (a !== null && b !== null && a.left === b.left && a.top === b.top && a.width === b.width && a.height === b.height);

/**
 * The slot's rectangle in the viewport, followed through resizes, every
 * render of the host and, while a pane shows, every commit (`Remeasure` in
 * components/compose/TerminalHost.tsx), and the measure that follows it.
 */
export function useSlotRect(slot: HTMLElement | null): [Rect | null, () => void] {
  const [rect, setRect] = useState<Rect | null>(null);
  // Compared here, not in a state updater: a host a context change rendered
  // keeps pending lanes on its old fiber, so React cannot drop a same-value
  // update eagerly and would render and commit once more for nothing.
  const last = useRef<Rect | null>(null);
  const measure = useRef(() => {});
  measure.current = () => {
    const r = slot?.getBoundingClientRect();
    const next = r ? { left: r.left, top: r.top, width: r.width, height: r.height } : null;
    if (sameRect(last.current, next)) return;
    last.current = next;
    setRect(next);
  };
  // A banner line or the splitter moves the slot without resizing the window.
  useLayoutEffect(() => measure.current());
  useEffect(() => {
    if (!slot) return;
    const on = () => measure.current();
    const observer = new ResizeObserver(on);
    observer.observe(slot);
    window.addEventListener("resize", on);
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", on);
    };
  }, [slot]);
  const [follow] = useState(() => () => measure.current());
  return [slot ? rect : null, follow];
}
