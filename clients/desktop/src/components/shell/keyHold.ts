// The keys typed while a dialog's chunk loads (components/shell/lazy.tsx).
// From the moment the dialog is asked for until its chunk has rendered and
// taken the focus, every key is caught on the window before any handler sees
// it, so none reaches the list, the reader or the keymap behind the dialog.
// Escape cancels the opening at once; the other keys are replayed, in order,
// on whatever holds the focus once the dialog has it, text typed into a field
// as the field's own input, so a quick `:` and a name land in the palette's
// search as they would with the chunk already there.

export type Hold = {
  /** The chunk rendered: run `after`, wait for the focus to move, replay the keys, stop holding. */
  release: (after?: () => void) => void;
  /** Stop holding and forget the keys (the opening was cancelled). */
  drop: () => void;
};

type Key = Pick<KeyboardEvent, "key" | "code" | "shiftKey" | "ctrlKey" | "altKey" | "metaKey">;

/** How many frames the replay waits for the dialog to take the focus. */
const FOCUS_FRAMES = 10;

const frame = (): Promise<void> =>
  new Promise((resolve) =>
    typeof window.requestAnimationFrame === "function" ? window.requestAnimationFrame(() => resolve()) : window.setTimeout(resolve, 16),
  );
const tick = (): Promise<void> => new Promise((resolve) => window.setTimeout(resolve, 0));

/** The events the replay dispatches, which the hold lets through. */
const replayed = new WeakSet<Event>();

function isTextField(el: Element | null): el is HTMLInputElement | HTMLTextAreaElement {
  if (el instanceof HTMLTextAreaElement) return !el.readOnly && !el.disabled;
  if (!(el instanceof HTMLInputElement) || el.readOnly || el.disabled) return false;
  return ["text", "search", "email", "url", "tel", "password", ""].includes(el.type);
}

/** Type one character into a field as a keystroke would: React sees an input event. */
function insert(el: HTMLInputElement | HTMLTextAreaElement, text: string): void {
  const start = el.selectionStart ?? el.value.length;
  const end = el.selectionEnd ?? el.value.length;
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  // The prototype's setter, so React's value tracker sees a change.
  Object.getOwnPropertyDescriptor(proto, "value")?.set?.call(el, el.value.slice(0, start) + text + el.value.slice(end));
  el.setSelectionRange?.(start + text.length, start + text.length);
  const event =
    typeof InputEvent === "function"
      ? new InputEvent("input", { bubbles: true, data: text, inputType: "insertText" })
      : new Event("input", { bubbles: true });
  replayed.add(event);
  el.dispatchEvent(event);
}

function replay(k: Key): void {
  const target = document.activeElement ?? document.body;
  const init = { ...k, bubbles: true, cancelable: true };
  const down = new KeyboardEvent("keydown", init);
  replayed.add(down);
  const typed = target.dispatchEvent(down);
  const printable = k.key.length === 1 && !k.ctrlKey && !k.metaKey && !k.altKey;
  if (typed && printable && isTextField(document.activeElement)) insert(document.activeElement, k.key);
  const up = new KeyboardEvent("keyup", init);
  replayed.add(up);
  (document.activeElement ?? document.body).dispatchEvent(up);
}

/** Start holding the keys; `cancel` runs on an Escape typed meanwhile. */
export function holdKeys(cancel?: () => void): Hold {
  const queue: Key[] = [];
  const before = document.activeElement;
  let done = false;
  let releasing = false;

  const catchKey = (e: KeyboardEvent) => {
    if (replayed.has(e)) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (e.type !== "keydown" || e.isComposing || ["Shift", "Control", "Alt", "Meta"].includes(e.key)) return;
    if (e.key === "Escape" && !releasing) {
      drop();
      cancel?.();
      return;
    }
    const { key, code, shiftKey, ctrlKey, altKey, metaKey } = e;
    queue.push({ key, code, shiftKey, ctrlKey, altKey, metaKey });
  };
  const types = ["keydown", "keypress", "keyup"] as const;
  for (const t of types) window.addEventListener(t, catchKey, true);

  function drop() {
    if (done) return;
    done = true;
    queue.length = 0;
    for (const t of types) window.removeEventListener(t, catchKey, true);
  }

  async function release(after?: () => void) {
    if (done || releasing) return;
    releasing = true;
    await frame();
    if (done) return;
    after?.();
    for (let i = 0; i < FOCUS_FRAMES && document.activeElement === before; i++) await frame();
    // One key at a time, each after React has rendered the last one.
    while (!done && queue.length > 0) {
      await tick();
      if (done) return;
      replay(queue.shift() as Key);
    }
    drop();
  }

  return { release: (after) => void release(after), drop };
}
