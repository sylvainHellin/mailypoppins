/**
 * `list.patch` applied to the flat message list the window holds (unit F5 of
 * the performance campaign): the rows one change touched, instead of the whole
 * list read again. The reducer decides when a patch applies (`reducer.ts`,
 * `listPatched`); this module is the pure part: a patch's ops over held rows,
 * a lean wire row as a held one, and the counts the patch moved.
 */
import type { MessageList } from "@/lib/gui-types";
import type { ListPatch, ListRow } from "@/protocol/generated";
import type { MessageListRow } from "@/protocol/types";

/**
 * The handshake capability by which a daemon says every change of a listing
 * reaches its clients as a `list.patch` (the sync-patches unit D3e). Its wire
 * name is not settled yet: this constant is the one place it is spelled, and
 * the desktop shell asks for it among the optional capabilities.
 */
export const LIST_PATCH_CAPABILITY = "list.patch";

/** `ord[0]` of a row stored without a date stamp, below every dated row (`mp_protocol::listing::ORD_UNDATED`). */
export const ORD_UNDATED = -(2 ** 53);

/** The most patches kept for replay over one list read in flight; past it the list is read again instead. */
export const PATCH_LOG_CAP = 64;

/** A flat message list, the one kind a patch applies to. */
export type FlatList = Extract<MessageList, { kind: "messages" }>;

const UNRESERVED = /[A-Za-z0-9\-._~@]/;

/** One selector segment percent-encoded as `mp_core::selector::encode` does: unreserved bytes kept, `%XX` for the rest. */
export function encodeSegment(segment: string): string {
  let out = "";
  for (const ch of segment) {
    if (ch.length === 1 && UNRESERVED.test(ch)) {
      out += ch;
      continue;
    }
    for (const b of new TextEncoder().encode(ch)) out += `%${b.toString(16).toUpperCase().padStart(2, "0")}`;
  }
  return out;
}

/** The selector every row of `account`'s `mailbox` starts with; a row's is this followed by its `key`. */
export function selectorPrefix(account: string, mailbox: string): string {
  return `mp://${encodeSegment(account)}/${encodeSegment(mailbox)}/`;
}

/** `message.list`'s `date_sort` for an `ord[0]`: the UTC instant as `%Y-%m-%dT%H:%M:%S`, `""` for a row without a date. */
export function dateSortOf(secs: number): string {
  if (secs === 0 || secs <= ORD_UNDATED) return "";
  const d = new Date(secs * 1000);
  return Number.isNaN(d.getTime()) ? "" : d.toISOString().slice(0, 19);
}

/** The `Message-ID` (with its angle brackets) and UID a row key spells: `<id-key>` or `<id-key>/<uid>` for a twin. */
function keyParts(key: string): { message_id: string; uid: number } {
  const slash = key.lastIndexOf("/");
  const base = slash >= 0 ? key.slice(0, slash) : key;
  const uid = slash >= 0 ? Number(key.slice(slash + 1)) : 0;
  let id = base;
  try {
    id = decodeURIComponent(base);
  } catch {
    // A malformed escape stays as sent; the selector, not this, names the row.
  }
  return { message_id: `<${id}>`, uid: Number.isInteger(uid) ? uid : 0 };
}

/**
 * A patch row as a held row. The lean row carries no `cc`, `reply_to`,
 * `bcc` or UID (only a pane reads them): an update keeps the held row's,
 * an insert has none (a twin's UID comes from its key).
 */
export function heldRow(row: ListRow, prefix: string, held: MessageListRow | undefined): MessageListRow {
  const parts = keyParts(row.key);
  const out: MessageListRow = {
    id: row.id,
    uid: held?.uid ?? parts.uid,
    message_id: held?.message_id ?? parts.message_id,
    from: row.from,
    to: row.to,
    cc: held?.cc ?? null,
    reply_to: held?.reply_to ?? null,
    bcc: held?.bcc ?? null,
    subject: row.subject,
    date_sort: dateSortOf(row.ord[0]),
    date_display: row.date_display,
    flags: {
      seen: row.flags.seen === true,
      answered: row.flags.answered === true,
      forwarded: row.flags.forwarded === true,
      flagged: row.flags.flagged === true,
    },
    has_attachments: row.has_attachments === true,
    is_invite: row.is_invite === true,
    selector: prefix + row.key,
  };
  if (row.note !== undefined) out.note = row.note;
  return out;
}

/** Whether `a` lists above `b`: `message.list`'s `date_sort DESC, id DESC`. */
function above(a: MessageListRow, b: MessageListRow): boolean {
  return a.date_sort !== b.date_sort ? a.date_sort > b.date_sort : a.id > b.id;
}

/** Where `row` goes in `rows`, which list in order. */
function placeOf(rows: readonly MessageListRow[], row: MessageListRow): number {
  let lo = 0;
  let hi = rows.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (above(rows[mid], row)) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** What a patch did to a held list: the list after it and how far the unread count moved. */
export type Patched = { list: FlatList; unread: number };

/**
 * `patch`'s ops over `list`, in order, or `"reset"` when one of them is a
 * `reset` (or an op this build does not know, applied as one). An insert of
 * a row already held is an update, and an update or remove of a row not held
 * changes nothing, so a patch laid twice over one list leaves what it left
 * once: the in-flight replay relies on it. The list's `total` becomes the
 * patch's, the daemon's count of the mailbox.
 */
export function applyListPatch(list: FlatList, patch: ListPatch): Patched | "reset" {
  if (patch.ops.some((op) => op.op === "reset" || op.op === "unknown")) return "reset";
  const prefix = selectorPrefix(list.account, list.mailbox);
  const rows = list.rows.slice();
  let unread = 0;
  const unseen = (r: MessageListRow | undefined) => (r && !r.flags.seen ? 1 : 0);
  for (const op of patch.ops) {
    if (op.op === "remove") {
      const at = rows.findIndex((r) => r.id === op.id);
      if (at < 0) continue;
      unread -= unseen(rows[at]);
      rows.splice(at, 1);
      continue;
    }
    if (op.op !== "insert" && op.op !== "update") continue;
    const at = rows.findIndex((r) => r.id === op.row.id);
    if (at < 0 && op.op === "update") continue;
    const old = at >= 0 ? rows[at] : undefined;
    const row = heldRow(op.row, prefix, old);
    unread += unseen(row) - unseen(old);
    if (at >= 0) rows.splice(at, 1);
    rows.splice(placeOf(rows, row), 0, row);
  }
  return { list: { ...list, rows, total: patch.total }, unread };
}
