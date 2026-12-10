// The dialogs, wizards and full-pane views the first screen does not show,
// each in its own chunk (scripts/check-bundle.ts holds the first paint to its
// budget). A lazy component takes the props of the one it stands for, so its
// call site does not change: closed and not yet loaded it renders nothing;
// opened before its chunk arrives it holds the keys typed meanwhile
// (keyHold.ts), shows its fallback (a view's loading pane, the screen that
// was there) so no frame is empty, starts the load at once and renders the
// component when it arrives; loaded, it renders the component while it is
// open and, once closed, until the component's dialog has finished closing
// (dialogSettled.ts), so the close and the return of the focus stay the
// component's own; closed, it renders nothing, and a store change renders no
// closed dialog.
//
// Every chunk loads once the app is idle after its first paint
// (`usePreloadWhenIdle`): the files are local in the app bundle, so a key
// normally finds its dialog loaded and opens it in the same frame.

import { useEffect, useLayoutEffect, useRef, useState, type ComponentType, type ReactNode } from "react";
import { holdKeys, type Hold } from "@/components/shell/keyHold";
import { DialogSettledContext, type DialogSettled } from "@/components/shell/dialogSettled";

type Chunk = { start: () => Promise<unknown>; loaded: () => boolean };
const chunks: Chunk[] = [];

/** How many lazy chunks have not loaded yet. */
export function unloadedChunks(): number {
  return chunks.filter((c) => !c.loaded()).length;
}

/** Start every lazy chunk's load; resolves once all have loaded. */
export function preloadLazy(): Promise<unknown> {
  return Promise.all(chunks.map((c) => c.start().catch(() => undefined)));
}

type Shown = { onLoaded?: () => void };

export type LazyComponent<P> = ComponentType<P & Shown> & {
  /**
   * Whether the chunk has settled: loaded, or its last load failed (the
   * component then retries when shown). With `wanted`, it starts the load and
   * renders the caller again once it settles, so a caller can hold back what
   * the component would push aside until it can draw in the same commit.
   */
  useSettled: (wanted: boolean) => boolean;
};

/**
 * `load` resolves to the component; `isOpen` reads from its props whether it
 * is shown; `fallback` is drawn in its place while it loads. Escape typed
 * while it loads closes it through its `onOpenChange`, or, with none, reaches
 * it once loaded. With `holdsKeys` false the keys typed while it loads go
 * where they would have gone, for a component that does not take the focus,
 * such as a banner.
 */
export function lazyComponent<P extends object>(
  load: () => Promise<ComponentType<P>>,
  isOpen: (props: P) => boolean,
  fallback: ReactNode = null,
  holdsKeys = true,
): LazyComponent<P> {
  let component: ComponentType<P> | null = null;
  let loading: Promise<ComponentType<P>> | null = null;
  let failed = false;
  const start = () =>
    (loading ??= load().then(
      (c) => {
        failed = false;
        return (component = c);
      },
      (e: unknown) => {
        loading = null;
        failed = true;
        throw e;
      },
    ));
  chunks.push({ start, loaded: () => component !== null });

  function useSettled(wanted: boolean): boolean {
    const [, rerender] = useState(0);
    const waiting = wanted && component === null && !failed;
    useEffect(() => {
      if (!waiting) return;
      let live = true;
      const settle = () => live && rerender((n) => n + 1);
      start().then(settle, settle);
      return () => {
        live = false;
      };
    }, [waiting]);
    return component !== null || failed;
  }

  function Lazy({ onLoaded, ...rest }: P & Shown) {
    const props = rest as P;
    const open = isOpen(props);
    const [, rerender] = useState(0);
    const waiting = open && component === null;
    const held = useRef<Hold | null>(null);
    // Closed, the component stays mounted until the dialogs in it have
    // finished closing or are gone, and then renders nothing (dialogSettled.ts).
    // `lingers`: it was open at a commit since then; `openNow`: at the last commit.
    const lingers = useRef(false);
    const openNow = useRef(open);
    const dialogs = useRef(0);
    const [settled] = useState(() => {
      const stop = () => {
        if (openNow.current || !lingers.current) return;
        lingers.current = false;
        rerender((n) => n + 1);
      };
      const told: DialogSettled & { stop: () => void } = {
        mounted: () => {
          dialogs.current++;
          return () => {
            if (--dialogs.current === 0) stop();
          };
        },
        settled: (o) => {
          if (!o) stop();
        },
        stop,
      };
      return told;
    });
    useLayoutEffect(() => {
      openNow.current = open;
      if (open) lingers.current = true;
      else if (dialogs.current === 0) settled.stop();
    });
    // Unmounted: whatever is still held or being replayed goes with it.
    useEffect(() => () => held.current?.drop(), []);
    useLayoutEffect(() => {
      if (!waiting) return;
      let live = true;
      const cancel = (props as { onOpenChange?: (open: boolean) => void }).onOpenChange;
      const hold: Hold = holdsKeys ? holdKeys(cancel ? () => cancel(false) : undefined) : { release: (after) => after?.(), drop: () => undefined };
      held.current = hold;
      start().then(
        () => {
          if (!live) return hold.drop();
          rerender((n) => n + 1);
          hold.release(() => onLoaded?.());
        },
        () => hold.drop(),
      );
      // Closed or unmounted while loading: the keys go. Loaded, `waiting`
      // turns false and the release carries on past this cleanup.
      return () => {
        if (component !== null) return;
        live = false;
        hold.drop();
      };
      // One hold per opening; the props it reads are the opening's.
      // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [waiting]);
    const Component = component;
    if (!Component) return waiting ? fallback : null;
    if (!open && !lingers.current) return null;
    return (
      <DialogSettledContext.Provider value={settled}>
        <Component {...props} />
      </DialogSettledContext.Provider>
    );
  }
  Lazy.displayName = "Lazy";
  return Object.assign(Lazy, { useSettled });
}

/** A module the first paint does not draw with, such as the sidebar's tooltips. */
export type LazyModule<T> = {
  /** The module once it has loaded, else null. */
  current: () => T | null;
  /** Start its load, again after a failed one; resolves once it has loaded. */
  load: () => Promise<T>;
  /** Call `listener` when it has loaded; returns the unsubscribe. */
  onLoaded: (listener: () => void) => () => void;
  /** Back to not loaded, for a test. */
  forget: () => void;
};

/**
 * A module its users load when they first need it (a hover, a focus) and the
 * idle preload loads otherwise; until then they draw without it.
 */
export function lazyModule<T>(load: () => Promise<T>): LazyModule<T> {
  let value: T | null = null;
  let loading: Promise<T> | null = null;
  const listeners = new Set<() => void>();
  const start = () =>
    (loading ??= load().then(
      (v) => {
        value = v;
        for (const listener of [...listeners]) listener();
        return v;
      },
      (e: unknown) => {
        loading = null;
        throw e;
      },
    ));
  chunks.push({ start, loaded: () => value !== null });
  return {
    current: () => value,
    load: start,
    onLoaded: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    forget: () => {
      value = null;
      loading = null;
    },
  };
}

/** A dialog whose props say it is shown with `open`, `dialog` or `prompt`. */
export function lazyOverlay<P extends object>(load: () => Promise<ComponentType<P>>): LazyComponent<P> {
  return lazyComponent(load, (p) => {
    const q = p as { open?: boolean; dialog?: unknown; prompt?: unknown };
    return Boolean(q.open ?? q.dialog ?? q.prompt);
  });
}

/** A component shown whenever it is rendered, such as a full-pane view, `fallback` until it loads. */
export function lazyView<P extends object>(load: () => Promise<ComponentType<P>>, fallback: ReactNode, holdsKeys = true): LazyComponent<P> {
  return lazyComponent(load, () => true, fallback, holdsKeys);
}

/** Load every lazy chunk once the app has painted and gone idle. */
export function usePreloadWhenIdle(): void {
  useEffect(() => {
    let cancelled = false;
    const idle = (run: () => void) =>
      typeof window.requestIdleCallback === "function" ? window.requestIdleCallback(run, { timeout: 2000 }) : window.setTimeout(run, 50);
    // A timeout after the paint the effect follows, then the next idle period.
    const timer = window.setTimeout(() => idle(() => !cancelled && void preloadLazy()), 0);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, []);
}
