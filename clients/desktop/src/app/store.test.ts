import { describe, expect, it } from "vitest";
import { createStore, deepEqual, shallowEqual } from "@/app/store";
import { initialState } from "@/app/state";

describe("the selector equalities", () => {
  it("shallowEqual compares each entry by identity", () => {
    expect(shallowEqual({ a: 1, b: "x" }, { a: 1, b: "x" })).toBe(true);
    expect(shallowEqual({ a: [1] }, { a: [1] })).toBe(false);
    expect(shallowEqual({ a: 1 }, { a: 1, b: undefined })).toBe(false);
  });

  it("shallowEqual compares a Set, a Map or a Date by identity, not by its (absent) own keys", () => {
    expect(shallowEqual(new Set([1]), new Set([2]))).toBe(false);
    expect(shallowEqual(new Map([[1, 1]]), new Map([[1, 2]]))).toBe(false);
    expect(shallowEqual(new Date(1), new Date(2))).toBe(false);
    const keys = new Set(["a"]);
    expect(shallowEqual(keys, keys)).toBe(true);
  });

  it("deepEqual compares nested plain objects and arrays by value", () => {
    expect(deepEqual({ a: [1, { b: "x" }], c: null }, { a: [1, { b: "x" }], c: null })).toBe(true);
    expect(deepEqual({ a: [1, { b: "x" }] }, { a: [1, { b: "y" }] })).toBe(false);
    expect(deepEqual([1, 2], [1, 2, 3])).toBe(false);
    expect(deepEqual({ a: 1 }, { a: 1, b: undefined })).toBe(false);
    expect(deepEqual([1], { 0: 1 })).toBe(false);
    expect(deepEqual(null, {})).toBe(false);
    expect(deepEqual(Number.NaN, Number.NaN)).toBe(true);
    expect(deepEqual({ at: new Date(1) }, { at: new Date(2) })).toBe(false);
    expect(deepEqual(new Map([[1, 1]]), new Map([[1, 2]]))).toBe(false);
  });

  it("deepEqual compares functions by identity", () => {
    const f = () => 1;
    expect(deepEqual({ f }, { f })).toBe(true);
    expect(deepEqual({ f }, { f: () => 1 })).toBe(false);
  });
});

describe("the store's notifications", () => {
  // Outside a test's act scope, as in the app.
  const outsideAct = async (run: () => Promise<void>) => {
    const g = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
    const was = g.IS_REACT_ACT_ENVIRONMENT;
    g.IS_REACT_ACT_ENVIRONMENT = false;
    try {
      await run();
    } finally {
      g.IS_REACT_ACT_ENVIRONMENT = was;
    }
  };
  const nextTask = () => new Promise((resolve) => setTimeout(resolve, 20));
  const counted = () => {
    const store = createStore(initialState());
    const seen: string[] = [];
    store.subscribe(() => seen.push(store.get().focus));
    return { store, seen };
  };

  it("gathers the changes made outside an event into one notification, as React batches their renders", () =>
    outsideAct(async () => {
      const { store, seen } = counted();
      store.dispatch({ type: "pane_focused", pane: "reader" });
      await Promise.resolve();
      store.dispatch({ type: "pane_focused", pane: "sidebar" });
      expect(store.get().focus).toBe("sidebar");
      expect(seen).toEqual([]);
      await nextTask();
      expect(seen).toEqual(["sidebar"]);
    }));

  it("notifies at once of a change made in an event, which React renders before the next frame", () =>
    outsideAct(async () => {
      const { store, seen } = counted();
      const onKey = () => store.dispatch({ type: "pane_focused", pane: "reader" });
      window.addEventListener("keydown", onKey);
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "j" }));
      window.removeEventListener("keydown", onKey);
      expect(seen).toEqual(["reader"]);
    }));

  it("carries a gathered change along with an event's, and notifies of it once", () =>
    outsideAct(async () => {
      const { store, seen } = counted();
      store.dispatch({ type: "pane_focused", pane: "sidebar" });
      const onKey = () => store.dispatch({ type: "pane_focused", pane: "reader" });
      window.addEventListener("keydown", onKey);
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "j" }));
      window.removeEventListener("keydown", onKey);
      expect(seen).toEqual(["reader"]);
      await nextTask();
      expect(seen).toEqual(["reader"]);
    }));
});
