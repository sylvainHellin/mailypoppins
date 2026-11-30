// <ReaderBody>: the message body as its own document, the `mpmsg` URL the
// Rust layer serves (clients/desktop/docs/rust-layer.md, "The reader").
//
// The frame is sandboxed with `allow-popups allow-scripts`: no same origin,
// no forms, no top navigation. `allow-popups` is there so that a
// `target=_blank` link reaches the Rust layer's `on_new_window`, which refuses
// it and logs it; without it the sandbox drops the click before Rust sees it.
// `allow-scripts` runs one script, the app's bridge (src-tauri/src/reader.rs
// `BRIDGE`), which the reader CSP admits by a nonce drawn for each response
// and which no sender script carries; never `allow-same-origin`, so the frame stays an opaque
// origin that cannot reach this document. The bridge scrolls the body on
// this window's messages and posts back the keys pressed inside the frame,
// which the keymap runs as its own (docs/reader.md, "The bridge").
// Remote content is blocked by the reader CSP the scheme sends as a header,
// except `https:` images under `[reader] remote_images` (docs/reader.md,
// "Remote images").
// A message without markup comes back as a plain-text document on the same
// URL (`X-Mp-Rendition: text`), so there is one path here.
//
// <ReaderText> is the reader's text mode (docs/reader.md, "Text mode"): the
// stored plain text `message_text` answers, the TUI preview's body, drawn on
// the app's own surface in its theme, with no frame. It flows in the reader's
// scroll container, so the reader's scroll keys move it.

import { Fragment, useEffect, useState } from "react";
import { FileText } from "lucide-react";
import { Skeleton } from "@/components/ui/skeleton";
import { cachedText, isQuoted, readText } from "@/app/readerMode";
import { readerKey } from "@/app/state";
import * as cmd from "@/lib/commands";
import { asGuiError, type GuiError } from "@/lib/gui-types";
import { readerSrc } from "@/lib/tauri";

/** The exact sandbox the reader frame runs in; a test pins it, and that it never holds `allow-same-origin`. */
export const READER_SANDBOX = "allow-popups allow-scripts";

/** The reader frame, while the reader shows a message in html mode; null otherwise. */
export function readerFrame(): HTMLIFrameElement | null {
  return document.querySelector<HTMLIFrameElement>('iframe[data-slot="reader-frame"]');
}

/** What the bridge obeys; anything else it ignores. */
export type FrameMessage = { type: "scroll"; dy: number } | { type: "scrollTo"; y: "top" | "bottom" };

/**
 * Post to the bridge, with target `"*"`: the frame's origin is opaque
 * ("null"), which no other target matches. False when no frame is shown.
 */
function postToFrame(message: FrameMessage): boolean {
  const target = readerFrame()?.contentWindow;
  if (!target) return false;
  target.postMessage(message, "*");
  return true;
}

/** Scroll the frame's body by `dy` pixels; false when the reader shows no frame. */
export function scrollReaderFrame(dy: number): boolean {
  return postToFrame({ type: "scroll", dy });
}

/** Scroll the frame's body to its top or bottom; false when the reader shows no frame. */
export function scrollReaderFrameTo(y: "top" | "bottom"): boolean {
  return postToFrame({ type: "scrollTo", y });
}

/** The longest `KeyboardEvent.key` taken from the frame ("ArrowDown", "PageDown" fit with room). */
const KEY_MAX = 32;

/**
 * A key the bridge forwarded, as the init of the keydown the keymap gets, and
 * the frame to dispatch it on; null for any other message. Taken only from
 * the reader frame's own window, only while the frame holds the focus (a key
 * pressed inside it is the only way it gets one), and only as
 * `{type: "key", key, ...}`.
 */
export function forwardedKey(e: MessageEvent): { frame: HTMLIFrameElement; init: KeyboardEventInit } | null {
  const frame = readerFrame();
  if (!frame || !frame.contentWindow || e.source !== frame.contentWindow) return null;
  if (document.activeElement !== frame) return null;
  const data: unknown = e.data;
  if (typeof data !== "object" || data === null) return null;
  const m = data as Record<string, unknown>;
  if (m.type !== "key" || typeof m.key !== "string" || m.key === "" || m.key.length > KEY_MAX) return null;
  return {
    frame,
    init: {
      key: m.key,
      code: typeof m.code === "string" && m.code.length <= KEY_MAX ? m.code : "",
      ctrlKey: m.ctrlKey === true,
      metaKey: m.metaKey === true,
      altKey: m.altKey === true,
      shiftKey: m.shiftKey === true,
    },
  };
}

/** `s` as one path segment, byte for byte as src-tauri's `reader::percent_encode` writes it. */
function segment(s: string): string {
  let out = "";
  for (const b of new TextEncoder().encode(s)) {
    const c = String.fromCharCode(b);
    out += /[A-Za-z0-9\-_.~]/.test(c) ? c : `%${b.toString(16).toUpperCase().padStart(2, "0")}`;
  }
  return out;
}

/**
 * The reader URL of a draft's send rendition, `draft.html` served by the same
 * scheme under the same policy and bridge (src-tauri `reader::draft_url`).
 */
export function draftReaderUrl(account: string, id: string): string {
  return `mpmsg://localhost/${segment(account)}/drafts/${segment(id)}`;
}

export type ReaderBodyProps = {
  /** `MessageMeta.html_url`, as the Rust layer hands it over, or a draft's `draftReaderUrl`. */
  htmlUrl: string;
  /**
   * How many `message.body_fetched` events named the message (`AppState.bodyRevs`):
   * a plain-text message whose evicted body the daemon was fetching loads
   * its document again when the fetch is over (PERSO-205).
   */
  bodyRev?: number;
  /** The message subject, for the frame's accessible name. */
  subject: string | null;
  /** What the frame's accessible name calls the document; a draft's preview says "Draft as sent". */
  label?: string;
};

export function ReaderBody({ htmlUrl, bodyRev = 0, subject, label }: ReaderBodyProps) {
  // Keyed on the URL, so a new message starts with the skeleton again, and
  // on the body revision, so a fetched body replaces the "being fetched" page.
  return <ReaderFrame key={`${htmlUrl}@${bodyRev}`} htmlUrl={htmlUrl} subject={subject} label={label} />;
}

function ReaderFrame({ htmlUrl, subject, label = "Message body" }: ReaderBodyProps) {
  const [loaded, setLoaded] = useState(false);
  return (
    <div data-slot="reader-body" className="relative min-h-80 flex-1">
      {loaded ? null : (
        <div aria-hidden="true" data-slot="reader-body-loading" className="absolute inset-0 flex flex-col gap-3 p-5">
          <Skeleton className="h-4 w-3/4" />
          <Skeleton className="h-4 w-2/3" />
          <Skeleton className="h-4 w-1/2" />
          <Skeleton className="mt-2 h-40 w-full" />
        </div>
      )}
      <iframe
        data-slot="reader-frame"
        src={readerSrc(htmlUrl)}
        sandbox={READER_SANDBOX}
        referrerPolicy="no-referrer"
        title={`${label}: ${subject ?? "(no subject)"}`}
        onLoad={() => setLoaded(true)}
        className={`absolute inset-0 size-full border-0 bg-reader-canvas ${loaded ? "" : "invisible"}`}
      />
    </div>
  );
}

export type ReaderTextProps = {
  /** The daemon instance the row id belongs to: a restarted daemon may give the id to another message. */
  instance: string;
  account: string;
  rowId: number;
  /** The message's `Message-ID`, which a row id is checked against. */
  messageId: string;
  /** The reader load the headers came from: a reload of the message reads its text again. */
  version: number;
  /** How many `message.body_fetched` events named the message: each reads its text again (PERSO-205). */
  bodyRev?: number;
  /** The message subject, for the text's accessible name. */
  subject: string | null;
};

type TextResult = { kind: "text"; body: string | null } | { kind: "error"; error: GuiError };

/**
 * The plain text of the open message, read once per daemon instance,
 * message, load and body revision and cached; a message change drops an answer still on its way. Line breaks
 * stay as stored, and a line quoted with `>` is muted. A body the daemon is
 * still fetching shows its sentence until `message.body_fetched` reads it again.
 */
export function ReaderText({ instance, account, rowId, messageId, version, bodyRev = 0, subject }: ReaderTextProps) {
  // A row id is per daemon instance (state.ts, `MessageRef`), so the cache
  // and the shown text are keyed by the instance and the Message-ID too.
  const message = `${instance}/${readerKey(account, rowId)}/${messageId}`;
  const key = `${message}@${version}.${bodyRev}`;
  const [shown, setShown] = useState<{ message: string; result: TextResult } | null>(() => {
    const hit = cachedText(key);
    return hit ? { message, result: { kind: "text", body: hit.body } } : null;
  });

  useEffect(() => {
    const hit = cachedText(key);
    if (hit) {
      setShown({ message, result: { kind: "text", body: hit.body } });
      return;
    }
    let live = true;
    readText(key, () => cmd.messageText(account, rowId).then((text) => ({ body: text.body, transient: text.transient })))
      .then((text) => {
        if (live) setShown({ message, result: { kind: "text", body: text.body } });
      })
      .catch((e: unknown) => {
        if (live) setShown({ message, result: { kind: "error", error: asGuiError(e) } });
      });
    return () => {
      live = false;
    };
  }, [account, rowId, key, message]);

  // A reload of the same message keeps its text up until the new one lands.
  const result = shown && shown.message === message ? shown.result : null;

  if (!result) {
    return (
      <div data-slot="reader-body" className="relative min-h-80 flex-1">
        <div aria-hidden="true" data-slot="reader-body-loading" className="flex flex-col gap-3 p-5">
          <Skeleton className="h-4 w-3/4" />
          <Skeleton className="h-4 w-2/3" />
          <Skeleton className="h-4 w-1/2" />
        </div>
      </div>
    );
  }
  if (result.kind === "error") {
    return (
      <p role="alert" data-slot="reader-body" className="p-5 text-sm text-destructive">
        The text did not load: {result.error.message}
      </p>
    );
  }
  if (result.body === null || result.body.trim() === "") {
    return (
      <div
        role="status"
        data-slot="reader-body"
        className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-sm text-muted-foreground"
      >
        <FileText aria-hidden="true" className="size-6" />
        <p>No text body</p>
        <p className="text-xs">t t shows the HTML version.</p>
      </div>
    );
  }
  const lines = result.body.replace(/\r\n?/g, "\n").replace(/\n$/, "").split("\n");
  return (
    <div data-slot="reader-body" className="flex-1 bg-background px-5 py-4">
      <pre
        aria-label={`Message text: ${subject ?? "(no subject)"}`}
        data-slot="reader-text"
        className="m-0 font-mono text-sm leading-relaxed break-words whitespace-pre-wrap text-foreground"
      >
        {lines.map((line, i) => (
          <Fragment key={i}>
            {i > 0 ? "\n" : null}
            {isQuoted(line) ? (
              <span data-quoted="true" className="text-muted-foreground">
                {line}
              </span>
            ) : (
              line
            )}
          </Fragment>
        ))}
      </pre>
    </div>
  );
}
