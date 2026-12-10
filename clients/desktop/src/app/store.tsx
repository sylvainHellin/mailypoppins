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

export function createStore(initial: AppState): Store {
  let state = initial;
  const listeners = new Set<() => void>();
  return {
    get: () => state,
    dispatch: (action) => {
      const next = reducer(state, action);
      if (next === state) return;
      state = next;
      for (const l of [...listeners]) l();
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

/** Equal by `Object.is`, or, for two plain objects or arrays, by `Object.is` on each of their own entries. */
export function shallowEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  if (ka.length !== Object.keys(b).length) return false;
  return ka.every((k) => Object.prototype.hasOwnProperty.call(b, k) && Object.is((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

/**
 * Equal by `Object.is`, or, for two plain objects or arrays, entry by entry
 * down to the leaves (anything else, such as a `Date`, by `Object.is`): for a selector that derives a small model (the
 * sidebar's) whose objects are new on every call.
 */
export function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (!plain(a) || !plain(b)) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  if (ka.length !== Object.keys(b).length) return false;
  return ka.every((k) => Object.prototype.hasOwnProperty.call(b, k) && deepEqual((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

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
