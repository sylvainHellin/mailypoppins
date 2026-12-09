import { fireEvent } from "@testing-library/react";

const FLAGS = ["valueMissing", "typeMismatch", "patternMismatch", "tooLong", "tooShort", "rangeUnderflow", "rangeOverflow", "stepMismatch", "customError"] as const;

/**
 * Hold a date or time field the way the WebView holds one typed only in part
 * (AM/PM unset, say): its value empty, `validity.badInput` set, and its own
 * validation, here a custom validity jsdom honours, refusing the form's
 * submit with "Invalid value" (PERSO-387). jsdom cannot type a partial entry.
 */
export function halfTyped(input: HTMLElement) {
  const el = input as HTMLInputElement;
  fireEvent.change(el, { target: { value: "" } });
  el.setCustomValidity("Invalid value");
  const native = el.validity;
  Object.defineProperty(el, "validity", {
    configurable: true,
    get: () => ({ ...Object.fromEntries(FLAGS.map((k) => [k, native[k]])), badInput: true, valid: false }),
  });
}
