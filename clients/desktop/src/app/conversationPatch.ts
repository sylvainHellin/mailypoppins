/**
 * `conversation.patch` applied to the conversation list the window holds
 * (unit F5b of the performance campaign), the twin of `listPatch.ts` for the
 * default view: the conversations one change altered, instead of the whole
 * list read again. The reducer decides when a patch applies (`reducer.ts`,
 * `conversationPatched`); this module is the pure part, a patch's ops over
 * held rows.
 */
import { stampOf } from "@/app/listPatch";
import type { MessageList } from "@/lib/gui-types";
import type { ConversationPatch, ConversationRow } from "@/protocol/generated";

/**
 * The handshake capability by which a daemon says every change of a
 * conversation listing reaches its clients as a `conversation.patch`, drafts
 * and notes included. With it, a change elsewhere in the account that no
 * patch of the held conversation list follows is, by contract, no reason to
 * read the list again. This constant is the one place the webview spells it.
 * The desktop shell's handshake (`connector.rs`) does not ask for it yet
 * (PERSO-408), so the webview still reads the list again.
 */
export const CONVERSATION_PATCH_CAPABILITY = "conversation.patch.complete";

/** A conversation list, the one kind a `conversation.patch` applies to. */
export type ConversationList = Extract<MessageList, { kind: "conversations" }>;

/**
 * The place a row lists at, `ord` descending: its own `ord`, which every row
 * of a daemon that patches carries, else the `[date_sort, latest]` it spells
 * (the conversation's `date_sort`, its newest member's across every mailbox).
 */
function ordOf(row: ConversationRow): [number, number] {
  return row.ord ?? [stampOf(row), row.latest.id];
}

/** Whether `a` lists above `b`. */
function above(a: ConversationRow, b: ConversationRow): boolean {
  const oa = ordOf(a);
  const ob = ordOf(b);
  return oa[0] !== ob[0] ? oa[0] > ob[0] : oa[1] > ob[1];
}

/** Where `row` goes in `rows`, which list in order. */
function placeOf(rows: readonly ConversationRow[], row: ConversationRow): number {
  let lo = 0;
  let hi = rows.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (above(rows[mid], row)) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** The `thread_id`s a patch's ops name, the conversations whose expansions it may have changed. */
export function touchedThreads(patch: ConversationPatch): Set<string> {
  return new Set(patch.ops.flatMap((op) => (op.op === "set" || op.op === "remove" ? [op.thread_id] : [])));
}

/**
 * Whether `patch` asks for the list to be read again: one of its ops is a
 * `reset`, an op this build does not know, or a `set` with a row without the
 * `ord` it is placed by.
 */
export function resetsConversations(patch: ConversationPatch): boolean {
  return patch.ops.some((op) => op.op === "reset" || op.op === "unknown" || (op.op === "set" && op.rows.some((r) => r.ord === undefined)));
}

/**
 * `patch`'s ops over `list`, in order, or `"reset"` when it resets the list
 * (`resetsConversations`). A `set` drops every held row of its conversation
 * and places each of its rows; a `remove` drops them. Both name the
 * conversation's state after the change, so a patch laid twice over one list
 * leaves what it left once: the in-flight replay relies on it. The patch
 * carries no total, and a listing's counts its rows, so the list's `total` is
 * its row count.
 */
export function applyConversationPatch(list: ConversationList, patch: ConversationPatch): ConversationList | "reset" {
  if (resetsConversations(patch)) return "reset";
  // Each op's `filter` copies before its `splice`, so the held rows are never written.
  let rows: ConversationRow[] = list.rows;
  for (const op of patch.ops) {
    if (op.op !== "set" && op.op !== "remove") continue;
    rows = rows.filter((r) => r.thread_id !== op.thread_id);
    if (op.op === "set") for (const row of op.rows) rows.splice(placeOf(rows, row), 0, row);
  }
  return { ...list, rows, total: rows.length };
}
