// When the reader starts work for the message just selected: its headers'
// read and its body's load. A move that came less than BURST_MS after the
// one before is part of a held key or a burst, so the work waits until
// BURST_MS passed without a move; the next move cancels it, and the messages
// the burst passed over are never read. A move after a pause starts at
// once, still through a timer, so a move already queued behind it goes first;
// the frame's load starts in the frame that paints the cursor's move
// (`inNextFrame`), so the new document is parsed only after that paint.
// BURST_MS spans a held key's repeat (30 ms on macOS at its fastest, about
// 33 ms on Windows, 40 ms under X11) with room for a busy frame, and stays
// under the 80 ms or so between two presses of a person who waits for the
// reader: a wider window made each such step wait out a burst that was none.
//
// Each kind of work keeps its own pace: the headers' read and the body's
// load both start for one move, and must not count as two moves in a burst.

export const BURST_MS = 50;

/** How long frame-paced work waits for an animation frame before it runs anyway. */
export const FRAME_FALLBACK_MS = 100;

/** Start `work` on the next task; the returned function cancels it. */
function nextTask(work: () => void): () => void {
  const timer = setTimeout(work, 0);
  return () => clearTimeout(timer);
}

/**
 * Start `work` in the next animation frame, the one that paints the current
 * commit: a navigation `work` starts there is requested before that paint,
 * and its document, which arrives in a task of its own, is parsed after it.
 * A window that paints nothing (hidden, minimised) still runs it, after
 * `fallbackMs`. The returned function cancels it.
 */
export function inNextFrame(work: () => void, fallbackMs = FRAME_FALLBACK_MS): () => void {
  let done = false;
  const run = () => {
    if (done) return;
    stop();
    work();
  };
  const frame = window.requestAnimationFrame(run);
  const fallback = setTimeout(run, fallbackMs);
  const stop = () => {
    done = true;
    window.cancelAnimationFrame(frame);
    clearTimeout(fallback);
  };
  return stop;
}

export class Pacer {
  private shown: string | null = null;
  private changedAt = Number.NEGATIVE_INFINITY;
  private burst = false;

  /** `start` runs the work of a move that came after a pause. */
  constructor(private readonly start: (work: () => void) => () => void = nextTask) {}

  /** The milliseconds the work for `key` waits; the first call for a key marks the change to it. */
  delay(key: string, now = performance.now()): number {
    if (key !== this.shown) {
      this.burst = now - this.changedAt < BURST_MS;
      this.shown = key;
      this.changedAt = now;
    }
    return this.quietIn(now);
  }

  /** The milliseconds until the moves stopped: 0 after a move that came after a pause, or once a burst is over. */
  quietIn(now = performance.now()): number {
    return this.burst ? Math.max(0, BURST_MS - (now - this.changedAt)) : 0;
  }

  /** Start `work` after `delay(key)`, or through `start` when that is 0; the returned function cancels it. */
  paced(key: string, work: () => void): () => void {
    const delay = this.delay(key);
    if (delay === 0) return this.start(work);
    const timer = setTimeout(work, delay);
    return () => clearTimeout(timer);
  }
}

/** The pace of the reader's headers' reads (src/app/data.ts): a read is a request off the main thread, so it starts at once. */
export const headersPace = new Pacer();

/**
 * The pace of the reader frame's loads (src/components/reader/ReaderBody.tsx):
 * a frame's navigation parses and lays out a document on the main thread, so
 * it starts in the frame that paints the cursor's move, and its document
 * lands after that paint instead of before it.
 */
export const bodyPace = new Pacer(inNextFrame);

/**
 * Run `work` once the moves `pace` follows stopped and the app is idle: at
 * once after a move that came after a pause, so it lands before a next move
 * a person makes, and only BURST_MS after the last move of a burst, so a held
 * key reads nothing ahead of the messages it passes over. The returned
 * function cancels it.
 */
export function whenIdle(work: () => void, pace: Pacer = headersPace): () => void {
  let idle: number | null = null;
  const timer = setTimeout(() => {
    if (typeof window.requestIdleCallback === "function") idle = window.requestIdleCallback(() => work(), { timeout: 1000 });
    else work();
  }, pace.quietIn());
  return () => {
    clearTimeout(timer);
    if (idle !== null) window.cancelIdleCallback(idle);
  };
}
