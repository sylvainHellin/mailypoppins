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
 * reaches its clients as a `list.patch` (the sync-patches unit D3e). With it,
 * an invalidate of a held flat list that no patch follows is, by contract,
 * no reason to read the list again. This constant is the one place the
 * webview spells it. The desktop shell's handshake (`connector.rs`) does not
 * ask for it yet (PERSO-408), so the webview still reads the list again.
 */
export const LIST_PATCH_CAPABILITY = "list.patch.complete";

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

/**
 * The `date_sort` `message.list` gives a row of this `ord[0]` and `Date:`
 * header (`wire_date_sort` in `src/daemon/methods/message.rs`). A stamp of
 * `0` or none is the header parsed again, which is a date only for the epoch
 * itself (ingest stamps an unparsable header `0`); a leap second keeps the
 * `:60` the header spells, which the stamp folds into `:59`.
 */
export function wireDateSort(secs: number, header: string): string {
  if (secs === 0 || secs <= ORD_UNDATED) return Date.parse(header) === 0 ? "1970-01-01T00:00:00" : "";
  const out = dateSortOf(secs);
  return header.includes(":60") && out.endsWith(":59") ? `${out.slice(0, -2)}60` : out;
}

/**
 * The `ord[0]` a listed row sorts by, read back from its `date_sort`: an
 * empty one is a stamp of `0` (an unparsable header), which lists above a
 * date before 1970. A row stored with no stamp at all, which ingest never
 * writes, lists at the bottom though it reads `0` here.
 */
export function stampOf(row: Pick<MessageListRow, "date_sort">): number {
  if (row.date_sort === "") return 0;
  const leap = row.date_sort.endsWith(":60") ? `${row.date_sort.slice(0, -2)}59` : row.date_sort;
  const ms = Date.parse(`${leap}Z`);
  return Number.isNaN(ms) ? 0 : Math.floor(ms / 1000);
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
 * The `ord[0]` of each row a patch built, which its `date_sort` cannot always
 * tell back: an empty one is both a stamp of `0` and a row with no stamp.
 */
const ords = new WeakMap<MessageListRow, number>();

/** The `ord[0]` `row` lists by: the patch's for a row one built, else read back from its `date_sort`. */
function ordOf(row: MessageListRow): number {
  return ords.get(row) ?? stampOf(row);
}

/**
 * A patch row as a held row, the one `message.list` gives for the same
 * stored message. The lean row carries no `cc`, `reply_to`, `bcc` or UID
 * (only a pane reads them), and its key spells the `Message-ID` cleaned: an
 * update keeps the held row's, an insert has none (a twin's UID comes from
 * its key) and the cleaned ID. An update keeps the held `date_sort` too,
 * since a row's `ord` never changes.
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
    date_sort: held?.date_sort ?? wireDateSort(row.ord[0], row.date_display),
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
  ords.set(out, row.ord[0]);
  return out;
}

/** Whether `a` lists above `b`: `message.list`'s stamp descending, then id descending. */
function above(a: MessageListRow, b: MessageListRow): boolean {
  const oa = ordOf(a);
  const ob = ordOf(b);
  return oa !== ob ? oa > ob : a.id > b.id;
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
