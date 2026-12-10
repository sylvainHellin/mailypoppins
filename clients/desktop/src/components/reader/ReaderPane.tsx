import { useLayoutEffect, useMemo, useRef } from "react";
import { Cloud, CloudDownload, FileDown, FileText, Forward, Globe, Paperclip, Reply, ReplyAll } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { ComposeSummary, DraftPreview } from "@/components/compose/DraftPreview";
import { TerminalSlot } from "@/components/compose/TerminalHost";
import { ReaderBody, ReaderText } from "@/components/reader/ReaderBody";
import { ReaderHeader } from "@/components/reader/ReaderHeader";
import { lazyView } from "@/components/shell/lazy";
import { ReaderToolbar } from "@/components/reader/ReaderToolbar";
import { InterceptedLinkNotice } from "@/components/reader/InterceptedLinkNotice";
import { NoteBand } from "@/components/notes/NoteBand";
import { READER_SCROLL_ID } from "@/app/actions";
import * as compose from "@/app/compose";
import { exportMessage, fetchHit, openHtml } from "@/app/attachments";
import { useAppSelector, useDispatch, useGetState } from "@/app/store";
import { usePaneFocused } from "@/hooks/use-pane-focused";
import { conversationDraft, filteredDrafts, isStale, readerKey, summaryDraft, type AppState, type SearchHit } from "@/app/state";

// The invitation card and the calendar's event card it draws load in their
// own chunk, like the calendar view that shares the event card: most mail
// is no invitation, and the chunk is in once the app is idle after its first
// paint. Its fallback is nothing: the reader holds an invitation back until it is in.
const InviteCard = lazyView(() => import("@/components/reader/InviteCard").then((m) => m.InviteCard), null);

/**
 * A server-only search hit: the store holds no row, so there is no body to
 * show, and a reply is built from the hit's own headers. Its attachments,
 * its read-only view, its `.eml` and a forward of it come from the server's
 * copy, which the daemon downloads without ingesting it (PERSO-174,
 * PERSO-155); a forward asks for its recipients first, as a stored
 * message's does. Fetch (`F`) downloads it into the store, after which the
 * reader opens it; its markup opens in the browser as it came.
 */
function ServerHitSummary({ hit }: { hit: SearchHit }) {
  const getState = useGetState();
  const dispatch = useDispatch();
  const fetching = useAppSelector((s) => s.fetching.includes(hit.key), Object.is);
  const src = hit.source
    ? { kind: "hit" as const, account: hit.account, message: hit.source, mailbox: hit.mailbox, message_id: hit.message_id }
    : null;
  return (
    <article aria-label={hit.subject || "(no subject)"} className="flex flex-col gap-3 px-5 py-4 text-sm">
      <div role="toolbar" aria-label="Message actions" className="flex flex-wrap items-center gap-1">
        <Button size="sm" variant="ghost" title="Reply (r)" disabled={!src} onClick={() => compose.reply(src, false, dispatch)}>
          <Reply aria-hidden="true" />
          Reply
        </Button>
        <Button size="sm" variant="ghost" title="Reply all (ca)" disabled={!src} onClick={() => compose.reply(src, true, dispatch)}>
          <ReplyAll aria-hidden="true" />
          Reply all
        </Button>
        <Button
          size="sm"
          variant="ghost"
          title="Forward (cf)"
          disabled={!src || hit.message_id === null}
          onClick={() => compose.forward(src, dispatch)}
        >
          <Forward aria-hidden="true" />
          Forward
        </Button>
        <Button
          size="sm"
          variant="ghost"
          title="Forward as attachment (cF)"
          disabled={!src || hit.message_id === null}
          onClick={() => compose.forward(src, dispatch, true)}
        >
          <Paperclip aria-hidden="true" />
          Forward as attachment
        </Button>
        <Button
          size="sm"
          variant="ghost"
          title="Fetch into the local store (F)"
          disabled={fetching || hit.message_id === null}
          aria-busy={fetching || undefined}
          onClick={() => void fetchHit(getState(), dispatch)}
        >
          <CloudDownload aria-hidden="true" />
          {fetching ? "Fetching…" : "Fetch"}
        </Button>
        {hit.source?.html_body ? (
          <Button size="sm" variant="ghost" title="Open HTML in browser (t b)" onClick={() => void openHtml(getState(), dispatch)}>
            <Globe aria-hidden="true" />
            Open in browser
          </Button>
        ) : null}
        <Button
          size="sm"
          variant="ghost"
          title="Export message as .eml (t e)"
          disabled={hit.message_id === null}
          onClick={() => exportMessage(getState(), dispatch)}
        >
          <FileDown aria-hidden="true" />
          Export .eml
        </Button>
      </div>
      <h2 className="text-lg font-semibold break-words">{hit.subject || "(no subject)"}</h2>
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
        <dt className="text-muted-foreground">From</dt>
        <dd className="break-words">{hit.from || "(no sender)"}</dd>
        <dt className="text-muted-foreground">Date</dt>
        <dd>{hit.date_display || "(no date)"}</dd>
        <dt className="text-muted-foreground">Mailbox</dt>
        <dd>{hit.mailbox}</dd>
      </dl>
      <p className="flex items-center gap-2 text-muted-foreground">
        <Cloud aria-hidden="true" className="size-4" />
        This message is on the server only; the store has no copy to show. Its attachments (t o, t s), its read-only view (e) and a
        forward come from the server's copy; Fetch (F) downloads it into the store.
      </p>
    </article>
  );
}

/**
 * What the reader pane shows, each field a value of the state or a string,
 * so `shallowEqual` keeps the pane from rendering on a change it does not
 * show: a read ahead of a neighbour's headers, a toast, a status tick.
 */
function paneSlice(s: AppState) {
  const { account, message, draft } = s.selection;
  const key = account && message ? readerKey(account, message.row_id) : null;
  const meta = s.reader.meta;
  const summary = summaryDraft(s);
  const shown = s.composeShown;
  return {
    account,
    draft,
    key,
    message: message !== null,
    reader: s.reader,
    // The Drafts listing and the follow only matter while a draft is selected.
    drafts: draft ? s.messages.data : null,
    draftFollow: draft ? s.draftFollow : null,
    memberDraft: draft ? conversationDraft(s) : null,
    serverHit: s.search && s.selection.hit ? s.search.hits.find((h) => h.key === s.selection.hit) : undefined,
    shown,
    embedded: shown ? s.compose[shown]?.kind === "embedded" : false,
    summaryAccount: summary?.account ?? null,
    summaryDraft: summary?.draft ?? null,
    readerMode: s.readerMode,
    instance: s.bootstrap?.instance_id ?? "",
    bodyRev: meta ? (s.bodyRevs[readerKey(meta.account, meta.row_id)] ?? 0) : 0,
    interceptNotice: s.interceptNotice,
  };
}

export function ReaderPane() {
  const v = useAppSelector(paneSlice);
  const dispatch = useDispatch();
  const focused = usePaneFocused("reader");
  const { account, draft, key, reader } = v;
  const listed = useMemo(() => (draft ? filteredDrafts(v.drafts, "").find((d) => d.id === draft) : undefined), [draft, v.drafts]);
  // The row an editor just closed on waits for Drafts to be read again: its
  // id may be one the daemon dropped (PERSO-382).
  const draftRow = listed && !(v.draftFollow?.account === account && v.draftFollow.path === listed.path) ? listed : undefined;
  const serverHit = v.serverHit;
  const fetched = key !== null && reader.key === key && reader.meta !== null;
  // An invitation's headers and body wait for its card's chunk (normally in
  // since the idle preload), so the card draws with them and never pushes a
  // shown body down.
  const invite = fetched && Boolean(reader.meta?.invite);
  const cardIn = InviteCard.useSettled(invite);
  const ready = fetched && (cardIn || !invite);
  const loading = key !== null && (!ready || isStale(reader.load)) && !reader.load.error;
  const meta = ready ? reader.meta : null;
  // The message view stays from message to message, so the next one starts at
  // the top only because this puts it there, before it is painted.
  const scrollRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (scrollRef.current) scrollRef.current.scrollTop = 0;
  }, [key]);
  // The embedded editor the reader area shows in place of the selection, or
  // its draft's summary once it exited with 0 (docs/shell.md, "Compose").
  const shown = v.shown;
  const summary = v.summaryAccount !== null && v.summaryDraft !== null ? { account: v.summaryAccount, draft: v.summaryDraft } : null;

  if (v.embedded) {
    return (
      <aside
        aria-label="Reader"
        data-pane="reader"
        data-focused={focused}
        className="flex h-full min-h-0 min-w-0 flex-col"
        onFocus={() => dispatch({ type: "pane_focused", pane: "reader" })}
      >
        <TerminalSlot />
      </aside>
    );
  }

  return (
    <aside
      aria-label="Reader"
      data-pane="reader"
      data-focused={focused}
      className="flex h-full min-h-0 min-w-0 flex-col"
      onFocus={() => dispatch({ type: "pane_focused", pane: "reader" })}
    >
      <div
        id={READER_SCROLL_ID}
        ref={scrollRef}
        tabIndex={0}
        data-roving="active"
        aria-label="Message"
        aria-busy={loading}
        className="flex min-h-0 flex-1 flex-col overflow-y-auto outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:-outline-offset-2 focus-visible:outline-ring"
      >
        {summary ? (
          <ComposeSummary key={shown} account={summary.account} draftId={summary.draft} />
        ) : draft && account ? (
          draftRow ? (
            <>
              <NoteBand />
              <DraftPreview key={`${account}/${draft}`} account={account} draft={draftRow} />
            </>
          ) : v.memberDraft === draft ? (
            // A conversation's draft member (ticket 0142): no Drafts listing to read it from.
            <ComposeSummary key={`${account}/${draft}`} account={account} draftId={draft} member />
          ) : null
        ) : serverHit ? (
          <ServerHitSummary hit={serverHit} />
        ) : !v.message ? (
          <div className="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-sm text-muted-foreground">
            <FileText aria-hidden="true" className="size-6" />
            <p>No message selected.</p>
            <p className="text-xs">j / k to move, Enter to read.</p>
          </div>
        ) : reader.load.error && reader.key === key ? (
          <p role="alert" className="p-5 text-sm text-destructive">
            This message did not load: {reader.load.error.message}
          </p>
        ) : (
          // One element for the selected message, loaded or loading, so its
          // frame stays from message to message (ReaderBody): an article once
          // the headers came, the skeleton while they load.
          <div
            role={meta ? "article" : undefined}
            aria-label={meta ? (meta.subject ?? "Message") : "Loading message"}
            className="flex flex-1 flex-col"
          >
            {meta ? (
              <ReaderToolbar meta={meta} />
            ) : (
              <div className="flex flex-col gap-3 p-5">
                <Skeleton className="h-6 w-2/3" />
                <Skeleton className="h-4 w-1/2" />
                <Skeleton className="h-4 w-1/3" />
              </div>
            )}
            {meta ? <ReaderHeader meta={meta} /> : null}
            {meta?.invite ? <InviteCard meta={meta} /> : null}
            {meta ? <NoteBand /> : null}
            {v.readerMode === "text" ? (
              meta ? (
                <ReaderText
                  instance={v.instance}
                  account={meta.account}
                  rowId={meta.row_id}
                  messageId={meta.message_id}
                  version={reader.load.loadedGen}
                  bodyRev={v.bodyRev}
                  subject={meta.subject}
                />
              ) : null
            ) : (
              <ReaderBody
                htmlUrl={meta?.html_url ?? null}
                bodyRev={meta ? v.bodyRev : 0}
                subject={meta?.subject ?? null}
              />
            )}
          </div>
        )}
      </div>
      {v.interceptNotice ? <InterceptedLinkNotice entry={v.interceptNotice} /> : null}
    </aside>
  );
}
