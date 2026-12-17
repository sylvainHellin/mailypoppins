// Keyboard routing the way the TUI routes it: global keys first, then the
// focused pane's. Keys are ignored while a text field has focus, except
// Escape, which leaves the field; an open dialog owns every key.
//
// A key pressed inside the reader frame stays in the frame's document; its
// bridge posts it here, and it is dispatched again as a keydown on the frame
// element, so it runs through this same handler as any other key
// (docs/reader.md, "The bridge").

import { useEffect, useRef, type Dispatch } from "react";
import { flushSync } from "react-dom";
import type { Action } from "@/app/reducer";
import { accountNames, conversationDraft, draftsShown, liveHolds, screenFor, type AppState } from "@/app/state";
import { hiddenNotice } from "@/app/views";
import { FILTER_INPUT_ID, HALF_PAGE, PAGE, READER_SCROLL_ID, runAction } from "@/app/actions";
import { CONTACTS_SEARCH_ID } from "@/app/contacts";
import { CALENDAR_JUMP_ID } from "@/app/calendar";
import { describeKey, paletteEntries, type ActionId, type Badge } from "@/keymap/catalog";
import { VIEW_AGNOSTIC_COMBOS, VIEW_SHARED_KEYS, viewKeyTable } from "@/keymap/viewKeys";
import { setPendingPrefix, type PendingPrefix } from "@/keymap/pendingPrefix";
import { forwardedKey, scrollReaderFrame, scrollReaderFrameTo } from "@/components/reader/ReaderBody";

const PREFIXES = new Set(["g", "f", "c", "t", "s"]);
/** One `j`/`k` step of the reader, in pixels. */
export const LINE_PX = 48;

const MESSAGE_KEYS: Record<string, ActionId> = {
  r: "reply",
  e: "open_editor",
  a: "archive",
  d: "delete",
  u: "toggle_read",
  "*": "toggle_flag",
  M: "move",
  B: "block_sender",
  // The note prompt (PERSO-315), from the list and the reader as the TUI's.
  n: "note",
};

const BADGE_TEXT: Record<Badge, string> = {
  M3: "arrives later in M3",
  M4: "arrives in M4",
  soon: "arrives in the next M1 unit",
  key: "is a key binding",
  menu: "is in the app menu",
  later: "is not in the desktop client yet",
};

/** The embedded editor's pane (components/compose/TerminalPane.tsx). */
export const TERMINAL_SELECTOR = '[data-slot="terminal"]';

/** True inside the embedded editor, whose keys are all the editor's. */
export function inTerminal(el: EventTarget | null): boolean {
  return el instanceof Element && el.closest(TERMINAL_SELECTOR) !== null;
}

export function isEditable(el: EventTarget | null): boolean {
  if (!(el instanceof HTMLElement)) return false;
  if (el.isContentEditable) return true;
  if (inTerminal(el)) return true;
  if (el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) return true;
  if (el instanceof HTMLInputElement) {
    return !["button", "checkbox", "radio", "submit", "reset", "range", "color"].includes(el.type);
  }
  return false;
}

/**
 * Scroll the reader. In html mode the body scrolls inside the frame, so a
 * line or a page goes to the frame's bridge, and a jump to the top or the
 * bottom moves the frame and the pane that holds the header block alike;
 * with no frame (text mode, a draft, a server-only hit) the pane scrolls.
 */
function scrollReader(by: number | "top" | "bottom"): void {
  const el = document.getElementById(READER_SCROLL_ID);
  const framed = typeof by === "number" ? scrollReaderFrame(by) : scrollReaderFrameTo(by);
  if (!el || (framed && typeof by === "number")) return;
  if (by === "top") el.scrollTop = 0;
  else if (by === "bottom") el.scrollTop = el.scrollHeight;
  else el.scrollTop += by;
}

/**
 * The continuations that act on the cursor row: the `c` compose family's
 * MESSAGE (`cr`, `ca`, `cf`, `cF`) and List (`ce`, `cA`, `cD`) keys and the
 * `t` family's attachment keys, from the list or the reader, never the
 * sidebar. `cn` is global.
 */
const COMPOSE_ROW_KEYS: Record<string, ActionId> = {
  cr: "reply",
  ca: "reply_all",
  cf: "forward",
  cF: "forward_as_attachment",
  ce: "edit_recipients",
  cA: "approve",
  cD: "demote",
  cX: "send_all",
  cL: "resolve_keep_local",
  cS: "resolve_keep_server",
  // The `t` family's attachment keys (MESSAGE `to`, `ts`, `te`, `tb`; List
  // `ta`) and the MESSAGE RSVP (`tv`).
  to: "open_attachment",
  ts: "save_attachment",
  te: "export_message",
  tb: "open_html",
  ta: "attach_file",
  tv: "rsvp",
  // Desktop only: the reader's text mode, from the list or the reader; the
  // TUI's `tt` is its thread view, which the desktop does not have yet.
  tt: "toggle_reader_mode",
};

/** Mail's prefix continuations that run from any pane. */
const MAIL_COMBOS: Record<string, ActionId> = {
  gg: "list_top",
  // The pane jumps, the TUI's `gm`, `gl` and `gr`.
  gm: "focus_sidebar",
  gl: "focus_list",
  gr: "focus_reader",
  ga: "open_account_picker",
  // Every mailbox by name, past the nine digits (ticket 0141).
  gf: "go_to_mailbox",
  // Desktop only: the TUI has no outbox view, and no `go`.
  go: "open_outbox",
  gj: "next_message",
  gk: "prev_message",
  fm: "focus_filter",
  // The TUI's "Search all mail": its Server Search form (PERSO-115).
  ff: "open_server_search",
  // The noted mail only, beside the flagged filter's `fF` (PERSO-315).
  fN: "toggle_noted_only",
  // The conversation view of the selected account (ticket 0142), from any pane.
  tc: "toggle_conversation_mode",
  cn: "new_draft",
  // Mail only: a view never arms `c`, as the TUI's do not.
  cs: "manage_signatures",
};

/** The keys keymap.json binds to expanding and folding a conversation row: `l` and `h`. */
const CONVERSATION_KEYS: ReadonlyMap<string, ActionId> = new Map(
  paletteEntries()
    .filter((p) => p.section === "EMAIL LIST" && (p.id === "expand_conversation" || p.id === "collapse_conversation"))
    .flatMap((p) => p.keys.map((k): [string, ActionId] => [k, p.id as ActionId])),
);

/** The `c` and `t` row keys whose action answers outside Drafts with a notice only. */
const DRAFTS_ONLY: ReadonlySet<ActionId> = new Set([
  "edit_recipients",
  "approve",
  "demote",
  "send_all",
  "attach_file",
  "resolve_keep_local",
  "resolve_keep_server",
]);

/** The Drafts-only keys that also reach a conversation's draft member (PERSO-146). */
const DRAFT_MEMBER_TOO: ReadonlySet<ActionId> = new Set(["edit_recipients", "approve", "demote"]);

/**
 * What a prefix combo (`gg`, `Space m`) does in this state: the action the
 * keymap runs, `"notice"` for a combo it does not bind (the KEYMAP row's
 * badge notice, if any), or null for one it ignores here.
 */
export function resolvePrefix(s: AppState, combo: string): ActionId | "notice" | null {
  const view = viewKeyTable(s.view);
  const own = view?.combos[combo] ?? VIEW_AGNOSTIC_COMBOS[combo];
  if (own) return own;
  // A view binds nothing else under a prefix, as the TUI's views do not.
  if (view) return null;
  if (MAIL_COMBOS[combo]) return MAIL_COMBOS[combo];
  if (COMPOSE_ROW_KEYS[combo]) return s.focus !== "sidebar" ? COMPOSE_ROW_KEYS[combo] : null;
  return "notice";
}

/**
 * The action a prefix combo would carry out here, or null: the keymap's own
 * resolution, less what the run would answer with a notice only (an action on
 * the hidden mailbox selection, or a Drafts-only key outside Drafts). The
 * which-key popup lists exactly these.
 */
export function prefixRuns(s: AppState, combo: string): ActionId | null {
  const id = resolvePrefix(s, combo);
  if (id === null || id === "notice") return null;
  if (hiddenNotice(s, id)) return null;
  // With one account the picker has nothing to offer, as the TUI's guard says.
  if (id === "open_account_picker" && accountNames(s).length < 2) return null;
  if (DRAFTS_ONLY.has(id) && !draftsShown(s) && !(DRAFT_MEMBER_TOO.has(id) && conversationDraft(s))) return null;
  return id;
}

/** The prefixes that arm in this state: a view's own, or Mail's families. */
export function armsPrefix(s: AppState, key: string): boolean {
  const view = viewKeyTable(s.view);
  return view ? view.prefixes.has(key) : PREFIXES.has(key) || key === " ";
}

/** Tab cycles panes only from a pane (or nothing); elsewhere it is the browser's. */
function tabIsOurs(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return true;
  if (target === document.body) return true;
  return target.closest("[data-pane]") !== null;
}

/** `getState` reads the store at each key, so a key typed before the last one rendered sees its change. */
export function useKeymap(getState: () => AppState, dispatch: Dispatch<Action>): void {
  const prefix = useRef<PendingPrefix | null>(null);

  useEffect(() => {
    // The armed prefix lives in the ref for the hot path and is published
    // for the which-key popup. As in the TUI it waits for the next key with
    // no timer: that key, Escape included, consumes it; a click, leaving the
    // window or focusing a field drops it.
    const disarm = () => {
      prefix.current = null;
      setPendingPrefix(null);
    };
    const arm = (key: string) => {
      const p = { key };
      prefix.current = p;
      setPendingPrefix(p);
    };
    /** The armed prefix, disarmed: any next key consumes it. */
    const take = () => {
      const p = prefix.current;
      if (p) disarm();
      return p;
    };

    // Over a full-pane view or the outbox view, a key for an action on the
    // hidden mailbox selection does nothing, from any pane.
    const run = (id: ActionId) => {
      if (!hiddenNotice(getState(), id)) runAction(id, getState(), dispatch);
    };
    const notice = (combo: string) => {
      const entry = describeKey(combo);
      if (entry && entry.badge) {
        dispatch({ type: "notice", text: `${entry.label} ${BADGE_TEXT[entry.badge]}` });
      }
    };

    const onKey = (e: KeyboardEvent) => {
      const s = getState();
      if (["Shift", "Control", "Alt", "Meta"].includes(e.key)) return;
      // The next key ends a pending prefix wherever it goes, resolved or not.
      const pending = take();
      if (e.defaultPrevented || e.isComposing) return;
      if (s.overlay !== null) return;
      if (screenFor(s) !== "shell") return;
      // An open menu (the reader's Copy) owns its keys, as a dialog does.
      if (e.target instanceof Element && e.target.closest('[role="menu"]')) return;

      // The embedded editor takes every key, Escape and Tab included; Cmd
      // combinations it hands back reach the menu and the webview, not here.
      if (inTerminal(e.target)) return;

      if (isEditable(e.target)) {
        if (e.key === "Escape") {
          e.preventDefault();
          (e.target as HTMLElement).blur();
          if ((e.target as HTMLElement).id === FILTER_INPUT_ID) {
            // Out of the field with the filter cleared, as the TUI's Escape
            // in its `/` field, and out of a search: the mailbox list returns.
            dispatch(s.search ? { type: "exit_search" } : { type: "filter_clear" });
          }
          // Out of the contacts search, which keeps its query, or the calendar's
          // date field: the list takes the keys.
          if ([CONTACTS_SEARCH_ID, CALENDAR_JUMP_ID].includes((e.target as HTMLElement).id)) dispatch({ type: "focus", pane: "list" });
        }
        return;
      }

      const handled = () => e.preventDefault();

      // History: Cmd+[ and Alt+Left go back, as a browser does.
      if ((e.metaKey && e.key === "[") || (e.altKey && e.key === "ArrowLeft")) {
        handled();
        return run("back");
      }
      // Desktop only: Cmd+P opens the palette beside the TUI's `:` and Ctrl+p,
      // the macOS habit; no menu item takes it (src-tauri/src/menu.rs).
      if (e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "p") {
        return handled(), run("open_palette");
      }
      if (e.metaKey || e.altKey) return;

      if (e.ctrlKey) {
        const k = e.key.toLowerCase();
        if (k === "p") return handled(), run("open_palette");
        if (k === "d") return handled(), pageBy(HALF_PAGE);
        if (k === "u") return handled(), pageBy(-HALF_PAGE);
        // The TUI's Ctrl+a is a List key.
        if (k === "a") return handled(), s.focus === "list" && run("mark_all");
        return;
      }

      // A full-pane view's table (Contacts, Calendar, Settings); null in Mail.
      const view = viewKeyTable(s.view);

      // A pending family prefix (`g`, `f`, `c`, `t`, `s`, Space). Escape, as
      // any key the family does not bind, only cancels it.
      if (pending) {
        handled();
        const combo = pending.key === " " ? `Space ${e.key}` : `${pending.key}${e.key}`;
        // In the reader `gg` is the top of the message, as `G` is its bottom.
        if (combo === "gg" && !view && s.focus === "reader") return scrollReader("top");
        const id = resolvePrefix(s, combo);
        if (id === "notice") return notice(combo);
        if (id) return run(id);
        return;
      }

      // A control marked as such (the calendars panel's checkboxes, the
      // reminder banner's buttons) takes its own Enter and Space, in every
      // view: no pane opens, selects or arms the Space prefix on them.
      if ((e.key === "Enter" || e.key === " ") && e.target instanceof Element && e.target.closest("[data-own-keys]")) return;

      // A full-pane view reads its own keys before any prefix arms, so it can
      // bind `c`, `t` or `r` without arming the mail families; only the
      // prefixes it names still arm, and what it neither binds nor shares
      // does nothing, as the TUI's views ignore the mail keys.
      if (view) {
        // Enter on a sidebar mailbox brings Mail back with it, whatever the view binds Enter to.
        if (e.key === "Enter" && s.focus === "sidebar") return handled(), run("select_mailbox");
        const id = view.keys[e.key];
        if (id) return handled(), run(id);
        if (armsPrefix(s, e.key)) {
          handled();
          return arm(e.key);
        }
        if (e.key === "Escape") return handled(), run("view_mail");
        // While a send is held, `U` cancels it from every view (the TUI's rule).
        if (e.key === "U" && liveHolds(s).length > 0) return handled(), run("cancel_hold");
        if (!VIEW_SHARED_KEYS.has(e.key)) {
          if (e.key.length === 1) handled();
          return;
        }
      } else if (armsPrefix(s, e.key)) {
        handled();
        return arm(e.key);
      }

      function pageBy(n: number) {
        if (getState().focus === "reader") scrollReader(n * LINE_PX);
        else dispatch({ type: "move_selection", to: n, relative: true });
      }

      function move(delta: 1 | -1) {
        const f = getState().focus;
        if (f === "sidebar") dispatch({ type: "move_sidebar_cursor", delta });
        else if (f === "list") dispatch({ type: "move_selection", to: delta, relative: true });
        else scrollReader(delta * LINE_PX);
      }

      // The outbox view owns the list pane's letter keys: `d` discards and
      // `R` retries the cursor row, Enter opens nothing, and the MESSAGE and
      // List keys have no row of theirs to act on.
      if (!view && s.outboxView && s.focus === "list" && e.key.length === 1 && !/^[jkJKG:?z/xX!1-9 ]$/.test(e.key)) {
        handled();
        if (e.key === "d") return run("outbox_discard");
        if (e.key === "R") return run("outbox_retry");
        if (e.key === "U" && liveHolds(s).length > 0) return run("cancel_hold");
        return;
      }

      switch (e.key) {
        case "Tab":
          if (!tabIsOurs(e.target)) return;
          handled();
          return run(e.shiftKey ? "focus_prev" : "focus_next");
        case ":":
          return handled(), run("open_palette");
        case "?":
          return handled(), run("toggle_help");
        case "z":
          return handled(), run("toggle_zoom");
        case "/":
          return handled(), run("focus_filter");
        case "J":
          return handled(), run("next_message");
        case "K":
          return handled(), run("prev_message");
        case "G":
          handled();
          if (s.focus === "reader") return scrollReader("bottom");
          return run("list_bottom");
        case "y":
          return handled(), run("copy_selector");
        // Desktop only: the TUI's search overlay fetches with `f`, which is
        // the find family's prefix here.
        case "F":
          handled();
          if (s.focus !== "sidebar") run("fetch_hit");
          return;
        // The TUI search overlay's `S`: the next order of the shown search's
        // hits (PERSO-273); bare `S` is free in every mail context.
        case "S":
          handled();
          if (s.search) run("cycle_search_order");
          return;
        // The TUI's `x` is global: it sends the Drafts list's cursor draft from any pane.
        case "x":
          return handled(), run("send");
        // Desktop only: the activity area sits outside every pane, so Tab never reaches it.
        case "X":
          return handled(), run("dismiss_notice");
        // The TUI's toggle of its log pane: here the activity area's notices.
        case "!":
          return handled(), run("toggle_activity");
        // The TUI's reminders overlay, from every view: here the reminder banner.
        case "R":
          return handled(), run("focus_reminders");
        // The notes list, every account's (PERSO-315), from any pane.
        case "N":
          return handled(), run("notes_list");
        case "Escape":
          handled();
          // The view hides the marks, so it closes before they clear.
          if (s.outboxView && s.focus !== "reader") return dispatch({ type: "close_outbox" });
          if (s.marked.keys.size > 0 && !s.outboxView) return run("mark_clear");
          if (s.search && s.focus !== "reader") return dispatch({ type: "exit_search" });
          if (s.layout === "narrow") return dispatch({ type: "up" });
          return run("clear_selection");
        case "Enter":
          if (s.focus === "sidebar") return handled(), run("select_mailbox");
          if (s.focus === "list" && s.outboxView) return handled();
          if (s.focus === "list") return handled(), run("open_message");
          return;
        case "j":
        case "ArrowDown":
          return handled(), move(1);
        case "k":
        case "ArrowUp":
          return handled(), move(-1);
        case "PageDown":
          return handled(), pageBy(PAGE);
        case "PageUp":
          return handled(), pageBy(-PAGE);
        case "Home":
          handled();
          if (s.focus === "reader") return scrollReader("top");
          return run("list_top");
        case "End":
          handled();
          if (s.focus === "reader") return scrollReader("bottom");
          return run("list_bottom");
        default:
          break;
      }
      // While a send is held, `U` cancels it; `u` stays toggle read (the TUI's rule, PERSO-447).
      if (e.key === "U" && liveHolds(s).length > 0) return handled(), run("cancel_hold");
      // `l` expands and `h` collapses the conversation under the cursor, from
      // its header or any of its members (ticket 0142), read from keymap.json's
      // EMAIL LIST rows; a flat list binds neither.
      const fold = CONVERSATION_KEYS.get(e.key);
      if (fold && s.focus === "list" && !s.search && s.messages.data?.kind === "conversations") {
        handled();
        return run(fold);
      }
      // The MESSAGE keys act from the list and the reader, as the TUI's do
      // from its list, headers and body; `v` is a List key.
      const message = MESSAGE_KEYS[e.key];
      if (message) {
        handled();
        if (s.focus !== "sidebar") run(message);
        return;
      }
      if (e.key === "v") {
        handled();
        if (s.focus === "list") run("mark_toggle");
        return;
      }
      if (/^[1-9]$/.test(e.key)) {
        handled();
        return dispatch({ type: "jump_mailbox", index: Number(e.key) - 1 });
      }
      if (e.key.length === 1) notice(e.key);
    };

    // Leaving the window, or moving the focus into a field or the embedded
    // editor, drops the prefix: the next key would never reach it. A click
    // anywhere drops it too, so a chord abandoned for the pointer never waits
    // for a later key.
    const onBlur = () => disarm();
    const onFocusIn = (e: FocusEvent) => {
      if (prefix.current && isEditable(e.target)) disarm();
    };
    const onPointerDown = () => {
      if (prefix.current) disarm();
    };

    // A key the reader frame's bridge forwarded. It is dispatched on the
    // frame element, this document's focused element while the focus is in
    // the frame, so onKey and every other keydown listener see it as a key
    // pressed there; no second routing path exists. The frame belongs to the
    // reader, which may not be the recorded pane yet (a click into the frame
    // need not reach the pane's focus handler), so the reader is recorded
    // first, synchronously, for onKey to read. Every other message is ignored
    // (forwardedKey).
    const onMessage = (e: MessageEvent) => {
      const forwarded = forwardedKey(e);
      if (!forwarded) return;
      if (getState().focus !== "reader") flushSync(() => dispatch({ type: "pane_focused", pane: "reader" }));
      forwarded.frame.dispatchEvent(new KeyboardEvent("keydown", { ...forwarded.init, bubbles: true, cancelable: true }));
    };

    window.addEventListener("keydown", onKey);
    window.addEventListener("blur", onBlur);
    window.addEventListener("focusin", onFocusIn);
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("message", onMessage);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("focusin", onFocusIn);
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("message", onMessage);
      disarm();
    };
  }, [getState, dispatch]);
}
