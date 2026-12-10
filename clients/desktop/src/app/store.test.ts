import { describe, expect, it } from "vitest";
import { deepEqual, shallowEqual } from "@/app/store";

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
