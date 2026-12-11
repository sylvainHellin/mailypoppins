// Attachments, the export, the browser and Markdown renditions and the fetch
// of a server-only hit (clients/desktop/docs/reader.md, "Attachments"): the
// TUI's `to`, `ts`, `te`, `tb`, `ta` and `e` on a received message, and its
// search overlay's `f`, here `F`. What the keys, the palette and the buttons run;
// the dialogs call the helpers at the bottom. A server-only hit is addressed
// as `message_fetch` addresses it, and the daemon reads its parts, its view
// and its `.eml` from the server's copy without ingesting it (PERSO-155).

import type { Dispatch } from "react";
import type { Action } from "@/app/reducer";
import {
  draftsShown,
  filteredDrafts,
  readerKey,
  sendingRefusal,
  type AppState,
  type AttachmentItem,
  type AttachmentOwner,
  type SearchHit,
} from "@/app/state";
import { isOpenable } from "@/app/search";
import { viewInEditor } from "@/app/compose";
import * as cmd from "@/lib/commands";
import { asGuiError, type Attachment, type DraftAttachments, type MessageSource } from "@/lib/gui-types";
import type { MessageAttachment } from "@/protocol/types";
import { homeDir, openPicker } from "@/lib/tauri";

/**
 * What an attachment key acts on: the cursor's message, which a server-only
 * hit is too, by its `source`, or the Drafts cursor draft. `hit` is the
 * search hit under the cursor, whose markup `tb` opens.
 */
type Subject =
  | { kind: "message"; account: string; source: MessageSource; subject: string; hit: SearchHit | null }
  | { kind: "draft"; account: string; draftId: string; subject: string; valid: boolean };

export const NO_HTML = "No HTML version available";
export const NO_MESSAGE_ID = "This hit carries no Message-ID; the server cannot be asked for it";

function notice(dispatch: Dispatch<Action>, text: string): void {
  dispatch({ type: "notice", text });
}

function failed(dispatch: Dispatch<Action>, account: string | null, text: string): void {
  dispatch({ type: "activity", kind: "failed", account, text });
}

/** The hit under the search's cursor, if the cursor is on one with no row. */
function cursorHit(s: AppState): SearchHit | null {
  if (!s.search || !s.selection.hit) return null;
  return s.search.hits.find((h) => h.key === s.selection.hit) ?? null;
}

/** A search hit's address: its row once the store holds one, else the hit itself. */
function hitSource(hit: SearchHit): MessageSource | null {
  if (hit.row_id !== null) return { kind: "row", row_id: hit.row_id };
  if (hit.message_id !== null) return { kind: "hit", mailbox: hit.mailbox, message_id: hit.message_id };
  return null;
}

function cursorSubject(s: AppState, dispatch: Dispatch<Action>): Subject | null {
  const account = s.search?.account ?? s.selection.account;
  if (!account) return null;
  const hit = cursorHit(s);
  if (hit) {
    const source = hitSource(hit);
    if (!source) {
      notice(dispatch, NO_MESSAGE_ID);
      return null;
    }
    return { kind: "message", account: hit.account, source, subject: hit.subject || "(no subject)", hit };
  }
  if (!s.search && draftsShown(s) && s.selection.draft) {
    const row = filteredDrafts(s.messages.data, "").find((d) => d.id === s.selection.draft);
    if (!row) return null;
    const valid = row.valid && row.diagnostic === null;
    return { kind: "draft", account, draftId: row.id, subject: row.subject || "(no subject)", valid };
  }
  const m = s.selection.message;
  if (!m) return null;
  const meta = s.reader.key === readerKey(account, m.row_id) ? s.reader.meta : null;
  return { kind: "message", account, source: { kind: "row", row_id: m.row_id }, subject: meta?.subject ?? "(no subject)", hit: null };
}

/**
 * A message's parts as `to` and `ts` list them: `message.attachments`, the
 * call `mp attachment open`, `mp attachment save` and the TUI make (PERSO-222), in the daemon's
 * reading order and each with its own `part`; for a server-only hit, the
 * server copy's.
 */
async function partsOf(account: string, source: MessageSource): Promise<AttachmentItem[]> {
  return listedItems(await cmd.messageAttachments(account, source));
}

/** The entries of a `message.attachments` listing, in its order, each keeping its `part`. */
function listedItems(parts: MessageAttachment[]): AttachmentItem[] {
  return parts.map((p) => ({ part: p.part, name: p.name, size: p.size, missing: false, inline: p.inline }));
}

/**
 * The reader header's list, from `message.get`'s record, which keeps stored
 * order: the real attachments first, then the body's inline images; `part`
 * stays the daemon's index.
 */
export function messageItems(parts: Attachment[]): AttachmentItem[] {
  const items = parts.map((p, part) => ({ part, name: p.name, size: p.size, missing: false, inline: p.inline }));
  return [...items.filter((i) => !i.inline), ...items.filter((i) => i.inline)];
}

/**
 * One entry of a draft's list as the preview shows it: a file, or a folder
 * with the files the daemon lists inside it, the ones its send attaches.
 */
export type DraftEntryItem = AttachmentItem & { folder: boolean; files: AttachmentItem[] };

/**
 * A draft's entries, each read from the daemon's answer (PERSO-215): a
 * folder is missing when it holds nothing to send, as the TUI's `o` says.
 */
export function draftEntriesOf(list: DraftAttachments): DraftEntryItem[] {
  return list.attachments.map((a) => {
    const folder = a.folder;
    const prefix = a.entry.trim().replace(/\/+$/, "");
    const files = folder
      ? a.files.map((f, file) => ({ part: a.index, file, name: `${prefix}/${f.slice(f.lastIndexOf("/") + 1)}`, size: null, missing: false }))
      : [];
    return { part: a.index, name: a.entry, size: null, missing: folder ? files.length === 0 : !a.exists, folder, files };
  });
}

/**
 * What `to` on a draft offers, the files the TUI's `o` offers: an entry's
 * file, or each file of a folder entry; an entry with nothing to send stays,
 * as missing.
 */
export function draftItemsOf(list: DraftAttachments): AttachmentItem[] {
  return draftEntriesOf(list).flatMap((e) => (e.files.length > 0 ? e.files : [{ part: e.part, name: e.name, size: e.size, missing: e.missing }]));
}

/** One item opens at once, several open the picker, as the TUI's `o`. */
export function openAmong(owner: AttachmentOwner, subject: string, items: AttachmentItem[], dispatch: Dispatch<Action>): void {
  if (items.length === 1) return void openItem(owner, items[0], dispatch);
  dispatch({ type: "open_attachments", dialog: { kind: "open", owner, subject, items } });
}

/**
 * `to`: one attachment opens at once, several open the picker, as the
 * TUI's; a draft lists the files its frontmatter names (ATT-04).
 */
export async function openAttachment(s: AppState, dispatch: Dispatch<Action>): Promise<void> {
  const subj = cursorSubject(s, dispatch);
  if (!subj) return;
  let owner: AttachmentOwner;
  let items: AttachmentItem[];
  try {
    if (subj.kind === "draft") {
      if (!subj.valid) return notice(dispatch, "This draft does not parse; fix it in the editor first");
      owner = { kind: "draft", account: subj.account, draftId: subj.draftId };
      items = draftItemsOf(await cmd.draftAttachments(subj.account, subj.draftId));
    } else {
      owner = { kind: "message", account: subj.account, source: subj.source };
      items = await partsOf(subj.account, subj.source);
    }
  } catch (e: unknown) {
    return failed(dispatch, subj.account, `Attachments failed: ${asGuiError(e).message}`);
  }
  if (items.length === 0) return notice(dispatch, "No attachments");
  openAmong(owner, subj.subject, items, dispatch);
}

/** `ts`: the Save dialog, every part checked, the last directory offered. */
export async function saveAttachment(s: AppState, dispatch: Dispatch<Action>): Promise<void> {
  const subj = cursorSubject(s, dispatch);
  if (!subj) return;
  if (subj.kind === "draft") return notice(dispatch, "A draft's attachments are files already; t o opens one");
  let items: AttachmentItem[];
  try {
    items = await partsOf(subj.account, subj.source);
  } catch (e: unknown) {
    return failed(dispatch, subj.account, `Attachments failed: ${asGuiError(e).message}`);
  }
  if (items.length === 0) return notice(dispatch, "No attachments");
  dispatch({ type: "open_attachments", dialog: { kind: "save", account: subj.account, source: subj.source, subject: subj.subject, items } });
}

/**
 * `te` (PERSO-174): the Save dialog's directory field for the message
 * itself, written as `<date>_<subject>.eml` by `message_export`, `mp mail
 * export`'s copy. Its `MessageSource` is a row or a hit: a hit the store
 * holds is that row, and for a server-only one the daemon downloads the
 * server's copy without ingesting it. A draft is a file already.
 */
export function exportMessage(s: AppState, dispatch: Dispatch<Action>): void {
  const subj = cursorSubject(s, dispatch);
  if (!subj) return;
  if (subj.kind === "draft") return notice(dispatch, "Export needs a received message; a draft is a file already");
  dispatch({ type: "open_attachments", dialog: { kind: "export", account: subj.account, source: subj.source, subject: subj.subject } });
}

/**
 * `tb`: the daemon's rendition of a stored message, a server-only hit's own
 * markup, or a draft as its send would build it (`draft.html`, PERSO-136),
 * in the default browser.
 */
export async function openHtml(s: AppState, dispatch: Dispatch<Action>): Promise<void> {
  const subj = cursorSubject(s, dispatch);
  if (!subj) return;
  if (subj.kind === "draft") {
    if (!subj.valid) return notice(dispatch, "This draft does not parse; fix it in the editor first");
    try {
      await cmd.draftHtmlOpen(subj.account, subj.draftId);
    } catch (e: unknown) {
      return failed(dispatch, subj.account, `Draft preview failed: ${asGuiError(e).message}`);
    }
    return notice(dispatch, "Opened in browser");
  }
  try {
    if (subj.source.kind === "hit") {
      const html = subj.hit?.source?.html_body;
      if (!html) return notice(dispatch, NO_HTML);
      await cmd.hitHtmlOpen(html);
    } else {
      const file = await cmd.htmlOpen(subj.account, subj.source.row_id);
      if (!file) return notice(dispatch, NO_HTML);
    }
  } catch (e: unknown) {
    return failed(dispatch, subj.account, `Open failed: ${asGuiError(e).message}`);
  }
  notice(dispatch, "Opened in browser");
}

/**
 * `e` on a received message (PERSO-92, the TUI's read-only view): the daemon
 * writes its Markdown rendition, read-only, and it opens by a draft's route
 * (`viewInEditor`). A server-only hit's is the daemon's rendering of the
 * server's copy (PERSO-155); a draft is the caller's (`e` edits it).
 */
export async function openMarkdown(s: AppState, dispatch: Dispatch<Action>): Promise<void> {
  const subj = cursorSubject(s, dispatch);
  if (!subj || subj.kind === "draft") return;
  await viewInEditor(dispatch, subj.account, subj.source, s.compose);
}

/** `ta`, Drafts only: the path dialog, until the native picker arrives. */
export function attachFile(s: AppState, dispatch: Dispatch<Action>): void {
  if (!draftsShown(s) || s.search) return notice(dispatch, "Attach file (t a) is only available in Drafts");
  const subj = cursorSubject(s, dispatch);
  if (!subj || subj.kind !== "draft") return;
  if (!subj.valid) return notice(dispatch, "This draft does not parse; fix it in the editor first");
  const busy = sendingRefusal(s, [{ account: subj.account, draft: subj.draftId }]);
  if (busy) return notice(dispatch, busy);
  dispatch({ type: "open_attachments", dialog: { kind: "attach", account: subj.account, draftId: subj.draftId, subject: subj.subject } });
}

/**
 * `F` on a server-only hit: `message_fetch` ingests it, and the hit becomes
 * the row it landed in. The TUI's words for a hit already stored and one
 * with no Message-ID.
 */
export async function fetchHit(s: AppState, dispatch: Dispatch<Action>): Promise<void> {
  const hit = cursorHit(s);
  if (!hit) {
    const onRow = s.search && s.selection.message;
    return notice(dispatch, onRow ? "Already in the local store" : "Fetch works on a server-only search result");
  }
  if (isOpenable(hit)) return notice(dispatch, "Already in the local store");
  if (hit.message_id === null) return notice(dispatch, "This hit carries no Message-ID; cannot fetch it");
  if (s.fetching.includes(hit.key)) return;
  dispatch({ type: "hit_fetch_started", key: hit.key });
  notice(dispatch, "Fetching…");
  try {
    const outcome = await cmd.messageFetch(hit.account, hit.mailbox, hit.message_id);
    dispatch({ type: "hit_fetched", key: hit.key, outcome });
  } catch (e: unknown) {
    dispatch({ type: "hit_fetch_failed", key: hit.key, error: asGuiError(e) });
  }
}

// ---------------------------------------------------------------------------
// What the dialogs and the buttons run
// ---------------------------------------------------------------------------

/** Open one attachment; resolves to why it did not, or null. */
export async function openItem(owner: AttachmentOwner, item: AttachmentItem, dispatch: Dispatch<Action>): Promise<string | null> {
  try {
    const file =
      owner.kind === "message"
        ? await cmd.attachmentOpen(owner.account, owner.source, item.part)
        : await cmd.draftAttachmentOpen(owner.account, owner.draftId, item.part, item.file);
    notice(dispatch, `Opened: ${file.name}`);
    return null;
  } catch (e: unknown) {
    const why = asGuiError(e).message;
    failed(dispatch, owner.account, `Open failed: ${why}`);
    return why;
  }
}

function files(n: number): string {
  return `${n} file${n === 1 ? "" : "s"}`;
}

/**
 * Save `parts` into `dir` as typed; resolves to why nothing was saved, or
 * null. The notice names the directory as the user typed it.
 */
export async function saveParts(
  account: string,
  source: MessageSource,
  parts: number[],
  dir: string,
  dispatch: Dispatch<Action>,
): Promise<string | null> {
  if (parts.length === 0) return "Pick at least one attachment to save";
  let saved;
  try {
    saved = await cmd.attachmentSave(account, source, parts, dir.trim());
  } catch (e: unknown) {
    return asGuiError(e).message;
  }
  dispatch({ type: "save_dir", dir });
  dispatch({ type: "overlay", overlay: null });
  const n = saved.saved.length;
  if (saved.failed.length === 0) {
    dispatch({ type: "activity", kind: "applied", account, text: `Saved ${files(n)} to ${dir.trim()}` });
  } else {
    const why = saved.failed.map((f) => f.error.message).join("; ");
    const text = `Saved ${n}/${n + saved.failed.length} files to ${dir.trim()} (${saved.failed.length} failed: ${why})`;
    dispatch({ type: "activity", kind: "failed", account, text });
  }
  return null;
}

/**
 * Export the message into `dir` as typed; resolves to why nothing was
 * written, or null. The notice names the file as it landed.
 */
export async function exportTo(account: string, source: MessageSource, dir: string, dispatch: Dispatch<Action>): Promise<string | null> {
  let exported;
  try {
    exported = await cmd.messageExport(account, source, dir.trim());
  } catch (e: unknown) {
    return asGuiError(e).message;
  }
  dispatch({ type: "save_dir", dir });
  dispatch({ type: "overlay", overlay: null });
  const landed = exported.path.slice(exported.path.lastIndexOf("/") + 1);
  dispatch({ type: "activity", kind: "applied", account, text: `Exported ${landed} to ${dir.trim()}` });
  return null;
}

/** `path` with the home directory written `~`, the form the fields take and a draft keeps portable. */
export function tildePath(path: string, home: string): string {
  const h = home.replace(/\/+$/, "");
  if (!h) return path;
  if (path === h) return "~";
  return path.startsWith(`${h}/`) ? `~${path.slice(h.length)}` : path;
}

/** A field's path with `~` expanded, for where the picker opens; null when it is not absolute. */
function pickerStart(typed: string, home: string): string | null {
  const t = typed.trim();
  if (t === "~" || t.startsWith("~/")) return home ? `${home.replace(/\/+$/, "")}${t.slice(1)}` : null;
  return t.startsWith("/") ? t : null;
}

/**
 * The native picker (`tauri-plugin-dialog`'s `open`): a folder for the Save
 * dialog, a file for Attach file, opened where the field points. Resolves to
 * the path picked, under the home directory written with `~`, or null when
 * the user closed the picker; rejects with a sentence when the window has no
 * picker (a browser under `pnpm dev`), and the typed field remains.
 */
export async function pickPath(kind: "directory" | "file", typed: string, title?: string): Promise<string | null> {
  let home = "";
  try {
    home = await homeDir();
  } catch {
    // No home to start from or to shorten with: the picker still opens.
  }
  let picked: unknown;
  try {
    picked = await openPicker({
      directory: kind === "directory",
      multiple: false,
      title: title ?? (kind === "directory" ? "Save attachments to" : "Attach file"),
      defaultPath: pickerStart(typed, home) ?? undefined,
    });
  } catch (e: unknown) {
    throw new Error(`The file picker did not open (${asGuiError(e).message}); type the path instead`);
  }
  return typeof picked === "string" && picked !== "" ? tildePath(picked, home) : null;
}

/** Attach `path` to the draft; resolves to why it was refused (the dialog stays open), or null. */
export async function attachPath(account: string, draftId: string, path: string, dispatch: Dispatch<Action>): Promise<string | null> {
  const typed = path.trim();
  if (!typed) return "Type the path of the file to attach";
  try {
    await cmd.draftAttach(account, draftId, typed);
  } catch (e: unknown) {
    return asGuiError(e).message;
  }
  dispatch({ type: "overlay", overlay: null });
  dispatch({ type: "activity", kind: "applied", account, text: `Attached ${typed} to ${draftId}` });
  return null;
}

/** Remove entry `index` from the draft's list; the new list, or null when refused (a notice says why). */
export async function removeItem(
  account: string,
  draftId: string,
  item: AttachmentItem,
  dispatch: Dispatch<Action>,
): Promise<DraftAttachments | null> {
  try {
    const list = await cmd.draftAttachmentRemove(account, draftId, item.part);
    dispatch({ type: "activity", kind: "applied", account, text: `Removed ${item.name} from ${draftId}` });
    return list;
  } catch (e: unknown) {
    failed(dispatch, account, `Remove failed: ${asGuiError(e).message}`);
    return null;
  }
}
