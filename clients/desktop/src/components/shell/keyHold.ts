// The keys typed while a dialog's chunk loads (components/shell/lazy.tsx).
// From the moment the dialog is asked for until its chunk has rendered and
// taken the focus, every key is caught on the window before any handler sees
// it, so none reaches the list, the reader or the keymap behind the dialog.
//
// Escape cancels the opening at once when the opening can be cancelled (the
// dialog has an `onOpenChange`); otherwise it is queued like any other key,
// so the loaded component receives it and closes as it would have.
//
// The other keys are replayed, in order, on whatever holds the focus once the
// dialog has it, each as a keydown and a keyup. A replayed event is
// untrusted, so the browser runs no default action for it: when no handler
// prevents the keydown, the replay does what the browser would have done.
// - A printable key in a text field is inserted as the field's own input,
//   Option (macOS) and AltGr characters included.
// - Backspace and Delete delete the selection, or the character before or
//   after the caret, through the same setter.
// - ArrowLeft, ArrowRight, Home and End move the caret in a text field (Home
//   and End to the line's ends in a textarea); ArrowUp and ArrowDown move it
//   to the start and the end of a single-line field, as on macOS.
// - Enter in a single-line field submits its form (implicit submission: the
//   default button, or the form itself when the field is its only one); in a
//   textarea it inserts a line break; on a button or a link it clicks it.
// - Space on a button, a checkbox or a radio clicks it.
// - Tab and Shift+Tab move the focus to the next or previous tabbable
//   element of the dialog, wrapping, as its focus trap would.
// - Any other key with no default that matters (function keys, PageUp, an
//   arrow outside a text field, whose default is a scroll) is sent as is.
// A key whose default the replay cannot reproduce ends the replay there and
// the keys after it are forgotten, since what they did depended on it: a key
// with Ctrl, Alt or Meta that no handler took (Ctrl+Backspace deletes a word,
// Ctrl+A selects all), a Shift+arrow selection, ArrowUp or ArrowDown in a
// textarea (they move between visual lines, which need the layout).

export type Hold = {
  /** The chunk rendered: run `after`, wait for the focus to move, replay the keys, stop holding. */
  release: (after?: () => void) => void;
  /** Stop holding and forget the keys (the opening was cancelled). */
  drop: () => void;
};

type Key = Pick<KeyboardEvent, "key" | "code" | "shiftKey" | "ctrlKey" | "altKey" | "metaKey">;
type TextField = HTMLInputElement | HTMLTextAreaElement;

/** How many frames the replay waits for the dialog to take the focus. */
const FOCUS_FRAMES = 10;

const frame = (): Promise<void> =>
  new Promise((resolve) =>
    typeof window.requestAnimationFrame === "function" ? window.requestAnimationFrame(() => resolve()) : window.setTimeout(resolve, 16),
  );
const tick = (): Promise<void> => new Promise((resolve) => window.setTimeout(resolve, 0));

/** The events the replay dispatches, which the hold lets through. */
const replayed = new WeakSet<Event>();

const TEXT_TYPES = ["text", "search", "email", "url", "tel", "password", ""];

function isTextField(el: Element | null): el is TextField {
  if (el instanceof HTMLTextAreaElement) return !el.readOnly && !el.disabled;
  if (!(el instanceof HTMLInputElement) || el.readOnly || el.disabled) return false;
  return TEXT_TYPES.includes(el.type);
}

/** The selection of a field; an email field has none, so its caret is at the end. */
function selection(el: TextField): [number, number] {
  const len = el.value.length;
  try {
    return [el.selectionStart ?? len, el.selectionEnd ?? len];
  } catch {
    return [len, len];
  }
}

function setCaret(el: TextField, at: number): void {
  try {
    el.setSelectionRange(at, at);
  } catch {
    // A field type with no selection API keeps its caret at the end.
  }
}

/** Replace `from..to` of a field as a keystroke would: React sees an input event. */
function edit(el: TextField, from: number, to: number, text: string, inputType: string): void {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  // The prototype's setter, so React's value tracker sees a change.
  Object.getOwnPropertyDescriptor(proto, "value")?.set?.call(el, el.value.slice(0, from) + text + el.value.slice(to));
  setCaret(el, from + text.length);
  const event =
    typeof InputEvent === "function"
      ? new InputEvent("input", { bubbles: true, data: text || null, inputType })
      : new Event("input", { bubbles: true });
  replayed.add(event);
  el.dispatchEvent(event);
}

const TABBABLE = "a[href], button, input, select, textarea, [tabindex], [contenteditable='true']";

function tabbables(scope: Element): HTMLElement[] {
  return [...scope.querySelectorAll<HTMLElement>(TABBABLE)].filter(
    (el) =>
      el.tabIndex >= 0 &&
      !(el as HTMLButtonElement).disabled &&
      !(el instanceof HTMLInputElement && el.type === "hidden") &&
      !el.closest("[hidden], [inert]") &&
      !el.hasAttribute("data-floating-ui-focus-guard"),
  );
}

/** Tab inside the dialog that holds the focus, wrapping, as its focus trap does. */
function tab(from: Element | null, back: boolean): void {
  const scope = from?.closest("[role='dialog'], [role='alertdialog']") ?? document.body;
  const all = tabbables(scope);
  if (all.length === 0) return;
  const at = from instanceof HTMLElement ? all.indexOf(from) : -1;
  const next = at < 0 ? (back ? all.length - 1 : 0) : (at + (back ? -1 : 1) + all.length) % all.length;
  all[next].focus();
}

/** Enter in a single-line field: the form's implicit submission. */
function submit(el: HTMLInputElement): void {
  const form = el.form;
  if (!form) return;
  const button = form.querySelector<HTMLButtonElement | HTMLInputElement>(
    "button[type='submit'], button:not([type]), input[type='submit']",
  );
  if (button?.disabled) return;
  const fields = [...form.elements].filter((f) => f instanceof HTMLInputElement && TEXT_TYPES.includes(f.type));
  if (!button && fields.length !== 1) return;
  if (typeof form.requestSubmit === "function") form.requestSubmit(button ?? undefined);
  else form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
}

const isPressable = (el: Element | null): el is HTMLElement =>
  el instanceof HTMLButtonElement ||
  (el instanceof HTMLInputElement && ["checkbox", "radio", "button", "submit", "reset"].includes(el.type)) ||
  el?.getAttribute("role") === "button";

/**
 * What the browser does for a keydown no handler prevented. False for a key
 * whose default the replay cannot reproduce.
 */
function defaultAction(k: Key, el: Element | null): boolean {
  // Option on macOS and AltGr elsewhere (Ctrl+Alt) type a character, which `key` already is.
  const printable = k.key.length === 1 && (!(k.ctrlKey || k.metaKey) || (k.ctrlKey && k.altKey && !k.metaKey));
  const modified = !printable && (k.ctrlKey || k.metaKey || k.altKey);
  if (modified) return false;
  if (k.key === "Tab") return tab(el, k.shiftKey), true;
  const field = isTextField(el) ? el : null;
  if (field) {
    const [start, end] = selection(field);
    const v = field.value;
    const area = field instanceof HTMLTextAreaElement;
    if (printable) return edit(field, start, end, k.key, "insertText"), true;
    switch (k.key) {
      case "Backspace":
        if (start !== end) edit(field, start, end, "", "deleteContentBackward");
        else if (start > 0) edit(field, start - 1, start, "", "deleteContentBackward");
        return true;
      case "Delete":
        if (start !== end) edit(field, start, end, "", "deleteContentForward");
        else if (end < v.length) edit(field, end, end + 1, "", "deleteContentForward");
        return true;
      case "Enter":
        if (area) edit(field, start, end, "\n", "insertLineBreak");
        else submit(field as HTMLInputElement);
        return true;
    }
    const caret: Record<string, () => number> = {
      ArrowLeft: () => (start !== end ? start : Math.max(0, start - 1)),
      ArrowRight: () => (start !== end ? end : Math.min(v.length, end + 1)),
      // lastIndexOf reads a negative start as 0, which would find a newline at 0 from the caret at 0.
      Home: () => (area && start > 0 ? v.lastIndexOf("\n", start - 1) + 1 : 0),
      End: () => {
        const nl = v.indexOf("\n", end);
        return area && nl >= 0 ? nl : v.length;
      },
      ArrowUp: () => 0,
      ArrowDown: () => v.length,
    };
    if (k.key in caret) {
      if (k.shiftKey || (area && (k.key === "ArrowUp" || k.key === "ArrowDown"))) return false;
      setCaret(field, caret[k.key]());
      return true;
    }
    return true;
  }
  if (k.key === "Enter" && (el instanceof HTMLButtonElement || el instanceof HTMLAnchorElement || el?.getAttribute("role") === "button")) {
    (el as HTMLElement).click();
  } else if (k.key === " " && isPressable(el)) {
    el.click();
  }
  return true;
}

/** Replay one key; false when the replay must stop there. */
function replay(k: Key): boolean {
  const target = document.activeElement ?? document.body;
  const init = { ...k, bubbles: true, cancelable: true };
  const down = new KeyboardEvent("keydown", init);
  replayed.add(down);
  const unhandled = target.dispatchEvent(down);
  const reproduced = unhandled ? defaultAction(k, document.activeElement) : true;
  const up = new KeyboardEvent("keyup", init);
  replayed.add(up);
  (document.activeElement ?? document.body).dispatchEvent(up);
  return reproduced;
}

/** Start holding the keys; `cancel`, when given, runs on an Escape typed meanwhile. */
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
    if (e.key === "Escape" && cancel && !releasing) {
      drop();
      cancel();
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
      if (!replay(queue.shift() as Key)) break;
    }
    drop();
  }

  return { release: (after) => void release(after), drop };
}
