import { afterEach, describe, expect, it, vi } from "vitest";
import { holdKeys, type Hold } from "@/components/shell/keyHold";

// The hold catches keys on the window while a chunk loads and replays them
// once the dialog is drawn. The replayed events are untrusted, so the browser
// runs no default action for them: the replay itself must type, delete, move
// the caret, submit and move the focus. jsdom runs no default action either,
// so it shows what a browser would leave undone.

let hold: Hold | null = null;
afterEach(() => {
  hold?.drop();
  hold = null;
  document.body.innerHTML = "";
});

/** Type keys as the user would while nothing is drawn yet. */
function type(...keys: string[]) {
  for (const key of keys) {
    const target = document.activeElement ?? document.body;
    target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
    target.dispatchEvent(new KeyboardEvent("keyup", { key, bubbles: true, cancelable: true }));
  }
}
const chars = (text: string) => [...text];

/** Draw the dialog the hold waits for, release, and wait for the replay to end. */
async function drawAndRelease(html: string, focus: string, wire?: () => void): Promise<void> {
  const done = new Promise<void>((resolve) => {
    const h = hold as Hold;
    h.release(() => {
      document.body.insertAdjacentHTML("beforeend", html);
      wire?.();
      document.querySelector<HTMLElement>(focus)?.focus();
    });
    // The release drops the hold once the queue is empty.
    const poll = () => (stillHolding() ? setTimeout(poll, 5) : resolve());
    setTimeout(poll, 5);
  });
  await done;
}

/** Whether the window still swallows a fresh key. */
function stillHolding(): boolean {
  const probe = new KeyboardEvent("keydown", { key: "F24", bubbles: true, cancelable: true });
  let reached = false;
  const seen = () => (reached = true);
  document.addEventListener("keydown", seen);
  document.body.dispatchEvent(probe);
  document.removeEventListener("keydown", seen);
  return !reached;
}

describe("the keys held while a chunk loads", () => {
  it("replays Backspace and Delete as edits of the field", async () => {
    hold = holdKeys();
    type(...chars("Add acx"), "Backspace", ...chars("count"));
    await drawAndRelease(`<div role="dialog"><input aria-label="search" /></div>`, "input");
    expect(document.querySelector("input")).toHaveValue("Add account");

    hold = holdKeys();
    type(...chars("xab"), "Home", "Delete", "End", "ArrowLeft", "Backspace");
    await drawAndRelease(`<div role="dialog"><input aria-label="other" /></div>`, "input[aria-label=other]");
    expect(document.querySelector("input[aria-label=other]")).toHaveValue("b");
  });

  // Each case: the key, the textarea's value, the caret, the value a browser leaves once "x" follows.
  it.each([
    ["Home", "\nab", 0, "x\nab"],
    ["Home", "\nab", 1, "\nxab"],
    ["Home", "ab\ncd", 3, "ab\nxcd"],
    ["End", "ab\n", 3, "ab\nx"],
    ["End", "ab\n", 2, "abx\n"],
    ["End", "ab\ncd", 0, "abx\ncd"],
  ])("keeps %s in the caret's line of a textarea holding %j, caret at %i", async (key, value, caret, expected) => {
    hold = holdKeys();
    type(key, "x");
    await drawAndRelease(`<div role="dialog"><textarea aria-label="body"></textarea></div>`, "textarea", () => {
      const area = document.querySelector("textarea") as HTMLTextAreaElement;
      area.value = value;
      area.setSelectionRange(caret, caret);
    });
    expect(document.querySelector("textarea")).toHaveValue(expected);
  });

  it("moves the focus on Tab and Shift+Tab, inside the dialog, wrapping", async () => {
    hold = holdKeys();
    type("Tab", "a");
    document.body.insertAdjacentHTML("beforeend", `<button>behind</button>`);
    await drawAndRelease(
      `<div role="dialog"><input aria-label="one" /><input aria-label="two" /><button disabled>off</button><input aria-label="three" tabindex="-1" /></div>`,
      "input[aria-label=one]",
    );
    expect(document.activeElement).toHaveAttribute("aria-label", "two");
    expect(document.querySelector("input[aria-label=two]")).toHaveValue("a");

    hold = holdKeys();
    const back = () => document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, bubbles: true, cancelable: true }));
    back();
    back();
    await drawAndRelease(`<div role="dialog" id="d2"><input aria-label="x" /><input aria-label="y" /></div>`, "#d2 input[aria-label=x]");
    // Back from x wraps to y, back again lands on x.
    expect(document.activeElement).toHaveAttribute("aria-label", "x");
  });

  it("submits the form of a held field on Enter, and presses a focused button on Enter and Space", async () => {
    const submitted = vi.fn((e: Event) => e.preventDefault());
    hold = holdKeys();
    type(...chars("hi"), "Enter");
    await drawAndRelease(`<div role="dialog"><form><input aria-label="name" /><button type="submit">Go</button></form></div>`, "input", () =>
      document.querySelector("form")?.addEventListener("submit", submitted),
    );
    expect(document.querySelector("input")).toHaveValue("hi");
    expect(submitted).toHaveBeenCalledTimes(1);

    const clicked = vi.fn();
    hold = holdKeys();
    type("Enter", " ");
    await drawAndRelease(`<div role="dialog"><button id="b">Press</button></div>`, "#b", () =>
      document.querySelector("#b")?.addEventListener("click", clicked),
    );
    expect(clicked).toHaveBeenCalledTimes(2);
  });

  it("queues an Escape when nothing cancels the opening, so the loaded component receives it", async () => {
    hold = holdKeys();
    type("a", "Escape", "b");
    // The hold still catches keys: the Escape did not end it.
    expect(stillHolding()).toBe(true);
    const seen: string[] = [];
    document.addEventListener("keydown", (e) => seen.push(e.key));
    await drawAndRelease(`<div role="dialog"><button id="b">x</button></div>`, "#b");
    expect(seen.filter((k) => k !== "F24")).toEqual(["a", "Escape", "b"]);
  });

  it("ends the opening on an Escape when it can be cancelled, and forgets the keys", async () => {
    const cancel = vi.fn();
    hold = holdKeys(cancel);
    type("a", "Escape");
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(stillHolding()).toBe(false);
  });

  it("stops the replay at a key it cannot reproduce and forgets the rest", async () => {
    hold = holdKeys();
    type(...chars("ab"));
    // Ctrl+Backspace deletes a word: a default no handler takes and the replay cannot redo.
    document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key: "Backspace", ctrlKey: true, bubbles: true, cancelable: true }));
    type(...chars("cd"));
    await drawAndRelease(`<div role="dialog"><input aria-label="f" /></div>`, "input");
    expect(document.querySelector("input")).toHaveValue("ab");
    expect(stillHolding()).toBe(false);
  });
});
