import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BURST_MS, inNextFrame, Pacer, whenIdle } from "@/app/readerPace";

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

  it("takes a held key's repeat for a burst, and a step a person makes after the reader showed the last one for a move", () => {
    const p = new Pacer();
    // A held key repeats every 30 ms on macOS at its fastest, 40 ms under X11.
    expect(p.delay("a", 1000)).toBe(0);
    expect(p.delay("b", 1030)).toBeGreaterThan(0);
    expect(p.delay("c", 1070)).toBeGreaterThan(0);
    // Pressing again once the reader showed the message: about 80 ms apart.
    const q = new Pacer();
    expect(q.delay("a", 1000)).toBe(0);
    expect(q.delay("b", 1080)).toBe(0);
    expect(q.delay("c", 1160)).toBe(0);
  });

  it("starts frame-paced work once, inside the next frame, and in a window that paints none after the fallback", () => {
    const frames: FrameRequestCallback[] = [];
    const raf = vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => frames.push(cb));
    try {
      const painted = vi.fn();
      inNextFrame(painted, 100);
      vi.advanceTimersByTime(50);
      expect(painted).not.toHaveBeenCalled();
      for (const cb of frames.splice(0)) cb(performance.now());
      expect(painted).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(200);
      expect(painted).toHaveBeenCalledTimes(1);

      const hidden = vi.fn();
      inNextFrame(hidden, 100);
      vi.advanceTimersByTime(99);
      expect(hidden).not.toHaveBeenCalled();
      vi.advanceTimersByTime(1);
      expect(hidden).toHaveBeenCalledTimes(1);
      for (const cb of frames.splice(0)) cb(performance.now());
      vi.advanceTimersByTime(10);
      expect(hidden).toHaveBeenCalledTimes(1);

      const cancelled = vi.fn();
      inNextFrame(cancelled, 100)();
      for (const cb of frames.splice(0)) cb(performance.now());
      vi.advanceTimersByTime(200);
      expect(cancelled).not.toHaveBeenCalled();
    } finally {
      raf.mockRestore();
    }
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
