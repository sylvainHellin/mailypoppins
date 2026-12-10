// The message list's window: every row has the same height, so only the rows
// in the viewport and an overscan on each side are mounted, under a padding
// that gives the scrollbar the full list's height.
//
// The window follows the cursor in the render that moves it: when the cursor,
// the row count or the focus sequence changes, the hook works out the scroll
// position that shows the cursor row (the nearest edge, as `scrollIntoView`
// with `block: "nearest"` would) and renders the window there, and a layout
// effect then scrolls the box to it. The row a move lands on is therefore in
// the DOM when the shell's focus effect looks for it, however far `G` or `gg`
// jumps; waiting for the scroll event to move the window let that effect run
// first, find no roving row and focus a header button instead. The list pane
// also keeps the cursor row mounted while a wheel or scrollbar scroll takes
// the window away from it, so the focused element never unmounts.

import { useLayoutEffect, useRef, useState, type CSSProperties, type RefObject } from "react";
import { flushSync } from "react-dom";

export const ROW_HEIGHT = 64;
/** The rows mounted above and below the viewport. */
export const OVERSCAN = 10;
/** The viewport's height before the scroll box is measured, and in jsdom, which lays nothing out. */
const FALLBACK_HEIGHT = 800;

export type Window = { start: number; end: number; padTop: number; padBottom: number };

const IN_FLOW: CSSProperties = { height: ROW_HEIGHT };

/**
 * A row's style: in the window's flow, or `pinned` out of it at the offset
 * of its 1-based `position`, for the cursor row kept mounted outside the window.
 */
export function rowStyle(position: number, pinned = false): CSSProperties {
  return pinned ? { height: ROW_HEIGHT, position: "absolute", top: (position - 1) * ROW_HEIGHT, left: 0, right: 0 } : IN_FLOW;
}

export function windowFor(count: number, scrollTop: number, viewport: number): Window {
  const first = Math.max(0, Math.floor(scrollTop / ROW_HEIGHT));
  const visible = Math.ceil(viewport / ROW_HEIGHT);
  const end = Math.min(count, first + visible + OVERSCAN);
  const start = Math.min(end, Math.max(0, first - OVERSCAN));
  return { start, end, padTop: start * ROW_HEIGHT, padBottom: (count - end) * ROW_HEIGHT };
}

/** The scroll position that shows row `index`, moving `top` as little as possible. */
export function revealTop(top: number, viewport: number, index: number, count: number): number {
  const row = index * ROW_HEIGHT;
  const max = Math.max(0, count * ROW_HEIGHT - viewport);
  const next = row < top ? row : row + ROW_HEIGHT > top + viewport ? row + ROW_HEIGHT - viewport : top;
  return Math.min(Math.max(0, next), max);
}

/**
 * Where the box is scrolled to; `apply` when the hook chose it and the box is
 * still to follow; `measured` once `height` is the box's own, not the fallback.
 */
type View = { top: number; height: number; apply: boolean; measured: boolean };
type Revealed = { cursor: number; count: number; seq: number; measured: boolean };

/**
 * The window of a list of `count` rows in the scroll box `ref`, which shows
 * row `cursor` (-1: none) whenever it, `count` or `seq` changes. `active` is
 * false while the box shows something else, which the hook then leaves alone.
 */
export function useWindow(
  ref: RefObject<HTMLElement | null>,
  count: number,
  cursor: number,
  seq: number,
  active: boolean,
): Window {
  const [view, setView] = useState<View>({ top: 0, height: FALLBACK_HEIGHT, apply: false, measured: false });
  const [revealed, setRevealed] = useState<Revealed>({ cursor: -1, count: -1, seq: -1, measured: false });

  // React's "state from the previous render": the reveal lands in this render,
  // not in an effect after it, so the window and the cursor row commit together.
  // The first render of a new box cannot measure it and reveals against the
  // fallback height; the box's first measure reveals again with its own.
  let shown = view;
  if (
    active &&
    cursor >= 0 &&
    (revealed.cursor !== cursor || revealed.count !== count || revealed.seq !== seq || revealed.measured !== view.measured)
  ) {
    setRevealed({ cursor, count, seq, measured: view.measured });
    const top = revealTop(view.top, view.height, cursor, count);
    if (top !== view.top) {
      shown = { ...view, top, apply: true };
      setView(shown);
    }
  }

  // The position the last commit rendered, which a scroll event compares against.
  const committed = useRef<View>(view);
  useLayoutEffect(() => {
    committed.current = view;
  }, [view]);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const height = () => el.clientHeight || FALLBACK_HEIGHT;
    const measure = (): View | null => {
      const top = el.scrollTop;
      const h = height();
      const v = committed.current;
      return v.top === top && v.height === h ? null : { top, height: h, apply: false, measured: true };
    };
    // A scroll or resize renders at once, and only when the box moved. An
    // update left in the queue, even one that changes nothing (the event a
    // jump's own scroll fires), sits there at a lower priority than a key's
    // render; that render skips it, and React's next render rebases on the
    // state before it and drops the reveal set during the key's render, so
    // `gg` after `G` scrolled back to the bottom.
    const update = () => {
      const next = measure();
      if (next) flushSync(() => setView(next));
    };
    // The first measure runs before this commit's reveal reaches the box: a
    // position still to apply stays the one to render, not the box's 0.
    const v = committed.current;
    if (!v.measured) setView({ ...v, top: v.apply ? v.top : el.scrollTop, height: height(), measured: true });
    el.addEventListener("scroll", update, { passive: true });
    const ro = typeof ResizeObserver === "function" ? new ResizeObserver(update) : null;
    ro?.observe(el);
    return () => {
      el.removeEventListener("scroll", update);
      ro?.disconnect();
    };
  }, [ref]);

  // Only a position the hook chose is pushed to the box: one read from a
  // scroll event is already there, and pushing it back would fight a scroll
  // still under way.
  useLayoutEffect(() => {
    const el = ref.current;
    if (el && view.apply && el.scrollTop !== view.top) el.scrollTop = view.top;
  }, [ref, view]);

  return windowFor(count, shown.top, shown.height);
}
