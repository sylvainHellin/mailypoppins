// The reader mode (clients/desktop/docs/reader.md, "Text mode"): `html`, the
// message's own markup in the sandboxed frame, or `text`, the stored plain
// text drawn on the app's surface as the TUI's preview shows it. Stored as the
// `reader_mode` key of desktop.json, read once at startup and kept in the
// store; `tt`, the toolbar's HTML | Text, Settings and the palette change it.

import { useEffect, type Dispatch } from "react";
import type { Action } from "@/app/reducer";
import { readerDraftKey, type AppState } from "@/app/state";
import type { ActionId } from "@/keymap/catalog";
import * as cmd from "@/lib/commands";
import { asGuiError } from "@/lib/gui-types";
import { forgetReads, joinRead } from "@/lib/inflight";

export type ReaderMode = "html" | "text";

export const READER_MODES: ReaderMode[] = ["html", "text"];

/** What an unset or unreadable setting means. */
export const DEFAULT_READER_MODE: ReaderMode = "html";

export const READER_MODE_LABELS: Record<ReaderMode, string> = { html: "HTML", text: "Text" };

/** A stored value as a mode; anything else is the default. */
export function parseReaderMode(value: string | null | undefined): ReaderMode {
  return READER_MODES.includes(value as ReaderMode) ? (value as ReaderMode) : DEFAULT_READER_MODE;
}

/** The stored mode; the default when unset or when the file does not read. */
export async function loadReaderMode(): Promise<ReaderMode> {
  try {
    return parseReaderMode(await cmd.settingGet("reader_mode"));
  } catch {
    return DEFAULT_READER_MODE;
  }
}

/** Keep the stored mode in the store once `setting_get` answers; html until then. */
export function useStoredReaderMode(dispatch: Dispatch<Action>): void {
  useEffect(() => {
    let live = true;
    void loadReaderMode().then((mode) => {
      if (live) dispatch({ type: "reader_mode_set", mode });
    });
    return () => {
      live = false;
    };
  }, [dispatch]);
}

/** Show `mode` at once, then store it; a refused write says so on the notice line. */
export async function saveReaderMode(dispatch: Dispatch<Action>, mode: ReaderMode): Promise<void> {
  dispatch({ type: "reader_mode_set", mode });
  try {
    await cmd.settingSet("reader_mode", mode);
  } catch (e: unknown) {
    dispatch({ type: "notice", text: `The reader mode was not saved: ${asGuiError(e).message}`, level: "error" });
  }
}

/** `tt`: the other mode. */
export function toggleReaderMode(s: AppState, dispatch: Dispatch<Action>): Promise<void> {
  return saveReaderMode(dispatch, s.readerMode === "html" ? "text" : "html");
}

const NO_HIDDEN_ROWS: ReadonlySet<ActionId> = new Set();
const READER_MODE_ROWS: ReadonlySet<ActionId> = new Set<ActionId>(["reader_html", "reader_text"]);

/**
 * The palette rows to leave out: "Reader: HTML" and "Reader: text" while the
 * reader shows a draft, whose preview `tt` toggles per draft and which ignores
 * the stored mode, so the rows would store it with nothing to see (PERSO-143).
 * One constant set per answer, so the palette's memo holds across renders.
 */
export function hiddenPaletteRows(s: AppState): ReadonlySet<ActionId> {
  return readerDraftKey(s) ? READER_MODE_ROWS : NO_HIDDEN_ROWS;
}

// ---------------------------------------------------------------------------
// The text body
// ---------------------------------------------------------------------------

/**
 * What `message_text` answered for one message: its body, or null when it has
 * no text; `transient` when the body is the daemon's sentence for one it is
 * fetching or could not get back (PERSO-205), which is shown and not kept.
 */
type CachedText = { body: string | null; transient?: boolean; truncated?: boolean };

const TEXT_CACHE_SIZE = 32;

/**
 * The bodies read so far, keyed by `<instance>/<readerKey>/<Message-ID>@<loadedGen>`:
 * a reload of the message reads its text again, and a row id a restarted
 * daemon gave to another message misses.
 */
const textCache = new Map<string, CachedText>();

export function cachedText(key: string): CachedText | undefined {
  return textCache.get(key);
}

/** The prefix of the text reads' keys in `joinRead`. */
const TEXT_READ = "message_text:";

/** Moved on by `forgetTexts`: a read started before it does not cache its answer. */
let textEra = 0;

/**
 * The text under `key`: cached, joined to the read on its way (StrictMode's
 * remount of the pane joins the first read, `joinRead`), or read with `read`
 * and remembered. A refused read is not kept, and neither is the daemon's
 * sentence for a body it does not have, so the next visit asks again.
 */
export function readText(key: string, read: () => Promise<CachedText>): Promise<CachedText> {
  const hit = textCache.get(key);
  if (hit) return Promise.resolve(hit);
  const era = textEra;
  return joinRead(TEXT_READ + key, () =>
    read().then((text) => {
      if (era === textEra && !text.transient) rememberText(key, text);
      return text;
    }),
  );
}

function rememberText(key: string, text: CachedText): void {
  textCache.delete(key);
  textCache.set(key, text);
  while (textCache.size > TEXT_CACHE_SIZE) {
    const oldest = textCache.keys().next().value;
    if (oldest === undefined) break;
    textCache.delete(oldest);
  }
}

/** Forget every body read and every read on its way; a test starts with none. */
export function forgetTexts(): void {
  textCache.clear();
  textEra += 1;
  forgetReads(TEXT_READ);
}

/** A line the sender quoted: `>` after optional leading blanks, as the TUI's preview marks it. */
export function isQuoted(line: string): boolean {
  return /^\s*>/.test(line);
}
