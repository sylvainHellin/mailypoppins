import { describe, expect, it, vi } from "vitest";
import { freshFields, submitEvent } from "@/app/eventForm";
import type { Action } from "@/app/reducer";
import { reducer } from "@/app/reducer";
import { initialState, type AppState, type EventCalendar } from "@/app/state";
import type { CalendarInfo, EventCreateParams } from "@/protocol/types";
import { invoke } from "@/test/tauri-mock";

const WORK = { key: "work/calendar", account: "work", id: "calendar", name: "Calendar", teams: false } as unknown as EventCalendar & CalendarInfo;

describe("a create whose answer was lost", () => {
  // The daemon session runs calls one after the other, and a call given up on
  // after its 10 s is still sent (mp-client, session.rs, `call_within`): the
  // form hears `timeout` while the daemon creates the event and invites.
  it("is retried under one transaction id, so the server makes one event", async () => {
    const reachedTheDaemon: EventCreateParams[] = [];
    vi.mocked(invoke)
      .mockImplementationOnce(async (_command, args) => {
        reachedTheDaemon.push((args as { params: EventCreateParams }).params);
        throw { kind: "timeout", message: "event.create: no answer from the daemon (timed out waiting on channel)" };
      })
      .mockImplementationOnce(async (_command, args) => {
        reachedTheDaemon.push((args as { params: EventCreateParams }).params);
        return { operation_id: "op-2", transaction_id: "mp-second" };
      });

    let s: AppState = initialState();
    const dispatch = (a: Action) => {
      s = reducer(s, a);
    };
    const fields = { ...freshFields([WORK], "work", "2026-12-28"), title: "Kick-off", to: "ada@example.com" };
    dispatch({ type: "open_event_form", dialog: { fields, calendars: [WORK], transactionId: null, error: null } });

    expect(await submitEvent(dispatch, s.eventDialog!)).toContain("no answer from the daemon");
    expect(s.overlay).toBe("event");
    expect(await submitEvent(dispatch, s.eventDialog!)).toBeNull();

    expect(reachedTheDaemon).toHaveLength(2);
    const [first, second] = reachedTheDaemon.map((p) => p.transaction_id);
    expect(first, "the first create carries no id, so its retry is a second event").toBeTruthy();
    expect(second).toBe(first);
  });
});
