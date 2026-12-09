import { afterEach, describe, expect, it, vi } from "vitest";
import { incompleteDateTime } from "@/components/calendar/dateTimeCheck";
import { halfTyped } from "@/test/dates";

function formWith(type: string, label: string) {
  const form = document.createElement("form");
  const input = document.createElement("input");
  input.type = type;
  input.setAttribute("aria-label", label);
  form.append(input);
  document.body.append(form);
  return { form, input };
}

const real = Intl.DateTimeFormat.prototype.resolvedOptions;

function clock(hour12: boolean) {
  vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions").mockImplementation(function (this: Intl.DateTimeFormat) {
    return { ...real.call(this), hour12 };
  });
}

describe("incompleteDateTime (PERSO-387)", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    document.body.replaceChildren();
  });

  it("asks for AM or PM only where the clock has twelve hours", () => {
    const { form, input } = formWith("datetime-local", "Start");
    halfTyped(input);
    clock(true);
    expect(incompleteDateTime(form)).toBe("Start is incomplete: enter the day, the month, the year, the hour, the minutes and AM or PM");
    clock(false);
    expect(incompleteDateTime(form)).toBe("Start is incomplete: enter the day, the month, the year, the hour and the minutes");
  });

  it("passes a field that is whole or empty, and one that is disabled", () => {
    const { form, input } = formWith("date", "Last day");
    expect(incompleteDateTime(form)).toBeNull();
    halfTyped(input);
    expect(incompleteDateTime(form)).toBe("Last day is incomplete: enter the day, the month and the year");
    input.disabled = true;
    expect(incompleteDateTime(form)).toBeNull();
  });
});
