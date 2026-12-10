import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BURST_MS, Pacer, whenIdle } from "@/app/readerPace";

describe("the reader's pace", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("a move after a pause starts at once, one in a burst waits until the moves stop", () => {
    const p = new Pacer();
    expect(p.delay("a", 1000)).toBe(0);
    expect(p.delay("b", 1030)).toBe(BURST_MS);
    expect(p.delay("b", 1080)).toBe(BURST_MS - 50);
    expect(p.delay("c", 1500)).toBe(0);
  });

  it("reads ahead as soon as the app is idle after a move that came after a pause", () => {
    const p = new Pacer();
    p.delay("a", performance.now());
    const work = vi.fn();
    whenIdle(work, p);
    vi.advanceTimersByTime(1);
    expect(work).toHaveBeenCalledTimes(1);
  });

  it("reads nothing ahead until a burst stopped, and nothing once the next move cancelled it", () => {
    const p = new Pacer();
    p.delay("a", performance.now());
    vi.advanceTimersByTime(20);
    p.delay("b", performance.now());
    const work = vi.fn();
    whenIdle(work, p);
    vi.advanceTimersByTime(BURST_MS - 1);
    expect(work).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    expect(work).toHaveBeenCalledTimes(1);

    const cancelled = vi.fn();
    p.delay("c", performance.now());
    const cancel = whenIdle(cancelled, p);
    cancel();
    vi.advanceTimersByTime(BURST_MS * 2);
    expect(cancelled).not.toHaveBeenCalled();
  });
});
