// The calendar dialogs' own check of their date and time fields (PERSO-387).
// Left to itself, the WebView refuses a `datetime-local` typed only in part
// (AM/PM unset, say) with its own "Invalid value" bubble before the app's
// submit runs, so the forms are `noValidate`; and where no form submits (the
// RSVP dialog), the half-typed field reads as empty and the answer would go
// without it. The field's value is then empty and `validity.badInput` set,
// which says the entry is incomplete but not which part is missing, so the
// sentence names the field and every part a complete entry has.

/** What a field is called: its `aria-label`, else its `<label>`, else its `data-field`. */
function fieldName(el: HTMLInputElement): string {
  const label = el.labels?.[0]?.textContent?.trim();
  return el.getAttribute("aria-label") || label || el.dataset.field || "A date";
}

/** Whether the WebView's time fields show an AM/PM part: a twelve-hour clock in the window's locale. */
function twelveHour(): boolean {
  return new Intl.DateTimeFormat(undefined, { hour: "numeric" }).resolvedOptions().hour12 === true;
}

/**
 * The first date or time field under `root` the user left half typed, with
 * the sentence the dialog's alert shows, or null when every one is whole or empty.
 */
export function incompleteEntry(root: ParentNode | null): { input: HTMLInputElement; message: string } | null {
  const fields = root?.querySelectorAll<HTMLInputElement>('input[type="datetime-local"], input[type="date"]') ?? [];
  for (const el of fields) {
    if (el.disabled || !el.validity.badInput) continue;
    const parts =
      el.type === "date"
        ? "the day, the month and the year"
        : twelveHour()
          ? "the day, the month, the year, the hour, the minutes and AM or PM"
          : "the day, the month, the year, the hour and the minutes";
    return { input: el, message: `${fieldName(el)} is incomplete: enter ${parts}` };
  }
  return null;
}

/** The sentence of {@link incompleteEntry}, or null. */
export function incompleteDateTime(root: ParentNode | null): string | null {
  return incompleteEntry(root)?.message ?? null;
}
