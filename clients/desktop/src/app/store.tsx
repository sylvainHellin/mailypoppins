// The app store: the reducer behind a small external store, read with
// `useSyncExternalStore`. A component subscribes to the slice it shows with
// `useAppSelector`, and renders only when that slice changes: a cursor move
// renders the list and the reader, not the closed dialogs or the sidebar.
// `useAppState` still reads the whole state, for a component that shows
// most of it or is only mounted while it is open; `useGetState` reads it at
// the time of a call, for handlers that must not subscribe.

import { createContext, useContext, useEffect, useRef, useState, useSyncExternalStore, type Dispatch, type ReactNode } from "react";
import { reducer, type Action } from "@/app/reducer";
import { initialState, type AppState } from "@/app/state";
import { loadPrefs, savePrefs } from "@/app/prefs";

export type Store = {
  get: () => AppState;
  dispatch: Dispatch<Action>;
  subscribe: (listener: () => void) => () => void;
};

/** The events whose updates React renders before the next frame, as its own event priorities sort them. */
const INPUT_EVENTS = new Set(
  (
    "keydown keyup keypress click auxclick dblclick contextmenu mousedown mouseup pointerdown pointerup pointercancel " +
    "touchstart touchend touchcancel touchmove input change beforeinput submit focusin focusout focus blur " +
    "copy cut paste compositionstart compositionupdate compositionend dragstart dragend drop drag dragenter dragleave dragover " +
    "scroll wheel pointermove pointerenter pointerleave pointerover pointerout mousemove mouseenter mouseleave mouseover mouseout " +
    "select selectionchange toggle resize"
  ).split(" "),
);

/**
 * Whether subscribers learn of a change at once: in a user's input event
 * (a key, a click, a scroll) or a message another window posted (a key the
 * reader frame forwards), and in a test's act scope, which renders them when
 * it ends. A message on a port, such as React's own scheduling task, is no
 * input: `window.event` is set during it and the promise callbacks it runs.
 */
function urgent(): boolean {
  if ((globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT) return true;
  const e = typeof window === "undefined" ? undefined : window.event;
  if (e === undefined) return false;
  return INPUT_EVENTS.has(e.type) || (e.type === "message" && (e as MessageEvent).source !== null);
}

/**
 * A change made outside an event (a daemon answer or envelope) reaches the
 * subscribers in a task of its own, with every other change made before
 * it runs: `useSyncExternalStore` renders each notification at once, where
 * the context this store replaced let React gather such updates into one
 * render, so notifying each would commit once per answer.
 */
export function createStore(initial: AppState): Store {
  let state = initial;
  const listeners = new Set<() => void>();
  let pending = false;
  const notify = () => {
    pending = false;
    for (const l of [...listeners]) l();
  };
  let later: () => void;
  if (typeof MessageChannel === "function") {
    const channel = new MessageChannel();
    channel.port1.onmessage = () => pending && notify();
    // Node's port (the tests) would otherwise keep the process alive.
    (channel.port1 as { unref?: () => void }).unref?.();
    later = () => channel.port2.postMessage(null);
  } else {
    later = () => setTimeout(() => pending && notify(), 0);
  }
  return {
    get: () => state,
    dispatch: (action) => {
      const next = reducer(state, action);
      if (next === state) return;
      state = next;
      if (urgent()) notify();
      else if (!pending) {
        pending = true;
        later();
      }
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}

const StoreContext = createContext<Store | null>(null);

export function StoreProvider({ children, initial }: { children: ReactNode; initial?: AppState }) {
  const [store] = useState(() => createStore(initial ?? initialState(loadPrefs())));
  useEffect(() => {
    let prefs = store.get().prefs;
    savePrefs(prefs);
    return store.subscribe(() => {
      const next = store.get().prefs;
      if (next === prefs) return;
      prefs = next;
      savePrefs(next);
    });
  }, [store]);
  return <StoreContext.Provider value={store}>{children}</StoreContext.Provider>;
}

function useStore(): Store {
  const s = useContext(StoreContext);
  if (!s) throw new Error("store hook outside StoreProvider");
  return s;
}

/** The whole state: the component renders on every change. */
export function useAppState(): AppState {
  const store = useStore();
  return useSyncExternalStore(store.subscribe, store.get);
}

/**
 * Equal by `Object.is`, or, for two plain objects or arrays, entry by entry
 * with `entry`. Anything else, such as a `Set`, a `Map` or a `Date`, is
 * compared by `Object.is`: it has no own keys to compare.
 */
function sameEntries(a: unknown, b: unknown, entry: (x: unknown, y: unknown) => boolean): boolean {
  if (Object.is(a, b)) return true;
  if (!plain(a) || !plain(b) || Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  if (ka.length !== Object.keys(b).length) return false;
  return ka.every((k) => Object.prototype.hasOwnProperty.call(b, k) && entry((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

/** Equal by `Object.is`, or, for two plain objects or arrays, by `Object.is` on each of their own entries. */
export const shallowEqual = (a: unknown, b: unknown): boolean => sameEntries(a, b, Object.is);

/**
 * Equal by `Object.is`, or, for two plain objects or arrays, entry by entry
 * down to the leaves: for a selector that derives a small model (the
 * sidebar's) whose objects are new on every call.
 */
export const deepEqual = (a: unknown, b: unknown): boolean => sameEntries(a, b, deepEqual);

/** An array or an object made by a literal, whose entries are all it holds (a `Date` or a `Map` is neither). */
function plain(v: unknown): v is object {
  if (typeof v !== "object" || v === null) return false;
  if (Array.isArray(v)) return true;
  const proto: unknown = Object.getPrototypeOf(v);
  return proto === Object.prototype || proto === null;
}

/**
 * The slice `select` reads: the component renders when it changes, compared
 * with `equal` (shallow by default, so a selector may build a fresh object
 * of the fields it needs).
 */
export function useAppSelector<T>(select: (s: AppState) => T, equal: (a: T, b: T) => boolean = shallowEqual): T {
  const store = useStore();
  const last = useRef<{ state: AppState; select: (s: AppState) => T; value: T } | null>(null);
  const snapshot = () => {
    const state = store.get();
    const prev = last.current;
    if (prev && prev.state === state && prev.select === select) return prev.value;
    const value = select(state);
    if (prev && equal(prev.value, value)) {
      last.current = { state, select, value: prev.value };
      return prev.value;
    }
    last.current = { state, select, value };
    return value;
  };
  return useSyncExternalStore(store.subscribe, snapshot);
}

/** Reads the current state when called; never subscribes. */
export function useGetState(): () => AppState {
  return useStore().get;
}

export function useDispatch(): Dispatch<Action> {
  return useStore().dispatch;
}
