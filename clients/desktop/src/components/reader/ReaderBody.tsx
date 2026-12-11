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
// scroll container, so the reader's scroll keys move it. It asks for the first
// `TEXT_BODY_LIMIT` bytes, as the TUI preview does, and a longer body ends on
// a "Load the rest" button that reads the whole text.

import { Fragment, memo, useEffect, useLayoutEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { FileText } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { cachedText, isQuoted, readText } from "@/app/readerMode";
import { bodyPace } from "@/app/readerPace";
import { readerKey } from "@/app/state";
import * as cmd from "@/lib/commands";
import { asGuiError, type GuiError } from "@/lib/gui-types";
import { readerSrc } from "@/lib/tauri";
import { replaceFrameDocument } from "@/components/reader/frameNav";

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
  /**
   * `MessageMeta.html_url`, as the Rust layer hands it over, or a draft's
   * `draftReaderUrl`; null while the next message's headers load, which keeps
   * the frame, hidden, for that message.
   */
  htmlUrl: string | null;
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

/** What the frame shows: a document, its body revision, and the frame's accessible name. */
type Target = { src: string; rev: number; title: string };

/**
 * What the frame was told to load: the document (`target`), the element that
 * loads it (`epoch`, a new one each time the frame is rebuilt), the `src` that
 * element was built with (`first`), how many documents replaced that one
 * (`nav`), and whether the last one loaded.
 */
type Shown = { target: Target; epoch: number; first: string; nav: number; loaded: boolean };

/**
 * The frame the reader shows: one element from message to message, which
 * replaces its document with the next message's (`replaceFrameDocument`), so
 * a move swaps a document instead of building a frame, and adds no history
 * entry a Back could take the frame to an earlier message by. The `src` stays
 * the one the element was built with: setting it again would push an entry.
 * A navigation is a new document in a new opaque origin, so nothing of the
 * last message (its scroll, its remote images, its form state) reaches the
 * next one, and the sandbox, the referrer policy and the CSP the scheme sends
 * stay as they were. The frame is rebuilt instead when the last document has
 * not loaded yet, so a load still on its way can never stand for the next
 * message, and on a new body revision of the same document, which a fetched
 * body replaces. Until the document asked for loaded, the frame is hidden
 * behind the skeleton, and a held key or burst loads nothing until it stops
 * (`paced`), so the messages it passes over load no body.
 */
export const ReaderBody = memo(function ReaderBody({ htmlUrl, bodyRev = 0, subject, label = "Message body" }: ReaderBodyProps) {
  const want: Target | null = htmlUrl === null ? null : { src: readerSrc(htmlUrl), rev: bodyRev, title: `${label}: ${subject ?? "(no subject)"}` };
  const wantKey = want ? `${want.src}@${want.rev}` : null;
  const [shown, setShown] = useState<Shown | null>(() => (want ? { target: want, epoch: 0, first: want.src, nav: 0, loaded: false } : null));
  const shownKey = shown ? `${shown.target.src}@${shown.target.rev}` : null;
  const wantRef = useRef(want);
  wantRef.current = want;
  const frameRef = useRef<HTMLIFrameElement>(null);

  const rebuild = (cur: Shown | null, next: Target): Shown => ({
    target: next,
    epoch: cur === null ? 0 : cur.epoch + 1,
    first: next.src,
    nav: 0,
    loaded: false,
  });
  const swap = (next: Target) =>
    setShown((cur) =>
      cur !== null && cur.loaded && cur.target.src !== next.src ? { ...cur, target: next, nav: cur.nav + 1, loaded: false } : rebuild(cur, next),
    );

  // A reused frame's next document, requested in the commit that asked for
  // it; a frame with no document to replace is built again for it.
  const epoch = shown?.epoch;
  const nav = shown?.nav ?? 0;
  useLayoutEffect(() => {
    if (nav === 0 || !shown) return;
    const f = frameRef.current;
    if (!f || !replaceFrameDocument(f, shown.target.src)) setShown((cur) => (cur === shown ? rebuild(cur, cur.target) : cur));
    // One request per replacement: `shown` is that replacement's.
  }, [epoch, nav]);
  // A frame with no message loaded takes the next document in this commit.
  // One showing a message keeps it, hidden from this render on, until the
  // animation frame that paints the cursor's move (`bodyPace` waits for it),
  // which renders the swap at once, so the navigation is requested before
  // that paint and its document lands after it, never holding up the
  // cursor's frame. In a held key or burst either waits until the moves stopped.
  if (want !== null && wantKey !== shownKey && !shown?.loaded && bodyPace.delay(wantKey!) === 0) swap(want);

  useEffect(() => {
    if (wantKey === null || wantKey === shownKey) return;
    return bodyPace.paced(wantKey, () => flushSync(() => swap(wantRef.current!)));
  }, [wantKey, shownKey]);

  if (!shown) return <div data-slot="reader-body" className="relative min-h-80 flex-1">{bodyLoading}</div>;
  const visible = shown.loaded && wantKey === shownKey;
  // A title change of the shown document (its subject, once the headers came) needs no load.
  const title = wantKey === shownKey && want ? want.title : shown.target.title;
  return (
    <div data-slot="reader-body" className="relative min-h-80 flex-1">
      {visible ? null : bodyLoading}
      <iframe
        key={shown.epoch}
        ref={frameRef}
        data-slot="reader-frame"
        src={shown.first}
        sandbox={READER_SANDBOX}
        referrerPolicy="no-referrer"
        title={title}
        onLoad={() =>
          // Revealed in the load's own task, so the next frame can paint it.
          flushSync(() => setShown((cur) => (cur && cur.epoch === shown.epoch && cur.target === shown.target ? { ...cur, loaded: true } : cur)))
        }
        className={`absolute inset-0 size-full border-0 bg-reader-canvas ${visible ? "" : "invisible"}`}
      />
    </div>
  );
});

const bodyLoading = (
  <div aria-hidden="true" data-slot="reader-body-loading" className="absolute inset-0 flex flex-col gap-3 p-5">
    <Skeleton className="h-4 w-3/4" />
    <Skeleton className="h-4 w-2/3" />
    <Skeleton className="h-4 w-1/2" />
    <Skeleton className="mt-2 h-40 w-full" />
  </div>
);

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

type TextResult = { kind: "text"; body: string | null; truncated?: boolean } | { kind: "error"; error: GuiError };

/** How much of the text the first read asks for, the TUI preview's `PREVIEW_BODY_LIMIT`. */
export const TEXT_BODY_LIMIT = 64 * 1024;

/**
 * The plain text of the open message, read once per daemon instance,
 * message, load and body revision and cached; a message change drops an answer still on its way. Line breaks
 * stay as stored, and a line quoted with `>` is muted. A body the daemon is
 * still fetching shows its sentence until `message.body_fetched` reads it again.
 * The first read is capped at `TEXT_BODY_LIMIT`; "Load the rest" reads the
 * whole text under its own cache key and swaps it in.
 */
export const ReaderText = memo(function ReaderText({ instance, account, rowId, messageId, version, bodyRev = 0, subject }: ReaderTextProps) {
  // A row id is per daemon instance (state.ts, `MessageRef`), so the cache
  // and the shown text are keyed by the instance and the Message-ID too.
  const message = `${instance}/${readerKey(account, rowId)}/${messageId}`;
  const load = `${message}@${version}.${bodyRev}`;
  // The whole text, once asked for this load; the capped read otherwise.
  const [whole, setWhole] = useState<string | null>(null);
  const all = whole === load;
  const key = all ? `${load}#all` : load;
  const [shown, setShown] = useState<{ message: string; result: TextResult } | null>(() => {
    const hit = cachedText(key);
    return hit ? { message, result: { kind: "text", body: hit.body, truncated: hit.truncated } } : null;
  });

  useEffect(() => {
    const hit = cachedText(key);
    if (hit) {
      setShown({ message, result: { kind: "text", body: hit.body, truncated: hit.truncated } });
      return;
    }
    let live = true;
    readText(key, () =>
      cmd
        .messageText(account, rowId, all ? undefined : TEXT_BODY_LIMIT)
        .then((text) => ({ body: text.body, transient: text.transient, truncated: text.truncated })),
    )
      .then((text) => {
        if (live) setShown({ message, result: { kind: "text", body: text.body, truncated: text.truncated } });
      })
      .catch((e: unknown) => {
        if (live) setShown({ message, result: { kind: "error", error: asGuiError(e) } });
      });
    return () => {
      live = false;
    };
  }, [account, rowId, key, message, all]);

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
      {result.truncated ? (
        <Button data-slot="reader-text-rest" size="sm" variant="outline" className="mt-3" onClick={() => setWhole(load)}>
          Load the rest
        </Button>
      ) : null}
    </div>
  );
});
