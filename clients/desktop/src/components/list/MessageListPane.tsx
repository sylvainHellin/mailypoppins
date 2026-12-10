import { memo, useCallback, useMemo, useRef, type ReactNode } from "react";
import { Server, Search, SlidersHorizontal, StickyNote, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { ConversationMemberRow } from "@/components/list/ConversationMemberRow";
import { ConversationRow } from "@/components/list/ConversationRow";
import { DraftRow } from "@/components/list/DraftRow";
import { MessageRow } from "@/components/list/MessageRow";
import { useWindow } from "@/components/list/useWindow";
import { SearchOrderButton } from "@/components/search/SearchOrderButton";
import { SearchResults } from "@/components/search/SearchResults";
import { SearchStatusBar } from "@/components/search/SearchStatusBar";
import { FILTER_INPUT_ID, markOpenRead, runAction, runMutation } from "@/app/actions";
import { resolveRow } from "@/app/resolve";
import { useAppSelector, useDispatch, useGetState } from "@/app/store";
import { usePaneFocused } from "@/hooks/use-pane-focused";
import {
  conversationEntries,
  draftItems,
  entryAtCursor,
  expandable,
  filteredDrafts,
  filteredRows,
  memberKey,
  refusedWhileOpening,
  sendingKeysOf,
  targetKey,
  threadKey,
  type AppState,
} from "@/app/state";
import type { ConversationRow as Conversation, MessageListRow, ThreadMessage } from "@/protocol/types";

/**
 * What the pane shows: it renders when one of these changes, and a change
 * elsewhere in the state (a sync's progress, the reader's load) leaves it alone.
 */
function listSlice(s: AppState) {
  const account = s.selection.account;
  const { data, error } = s.messages;
  return {
    list: data,
    error: data ? null : error,
    refused: !data && refusedWhileOpening(s, account, error),
    filter: s.filter,
    notedOnly: s.notedOnly,
    draftPlaces: s.draftPlaces,
    expanded: s.expanded,
    account,
    mailbox: s.selection.mailbox,
    mailboxes: account ? s.mailboxes[account]?.data?.mailboxes : undefined,
    message: s.selection.message,
    draft: s.selection.draft,
    conversation: s.selection.conversation,
    search: s.search,
    focusSeq: s.focusSeq,
    marked: s.marked,
    compose: s.compose,
    pending: s.pending,
    sends: s.sends,
  };
}

export function MessageListPane() {
  const s = useAppSelector(listSlice);
  // The handlers read the state as it is when they run (the row toggles, the flags at the click).
  const getState = useGetState();
  const dispatch = useDispatch();
  const focused = usePaneFocused("list");
  const scrollRef = useRef<HTMLDivElement>(null);

  const list = s.list;
  const f = s.filter.trim();
  // Each of these walks every row: a render that changes neither the list nor
  // its narrowing (a move, a mark, a reader load) reuses them.
  const rows = useMemo(() => filteredRows(list, s.filter, s.notedOnly), [list, s.filter, s.notedOnly]);
  const drafts = useMemo(
    () => filteredDrafts(list, s.filter, s.notedOnly, s.draftPlaces),
    [list, s.filter, s.notedOnly, s.draftPlaces],
  );
  // A conversation list (ticket 0142) shows its headers and, under each expanded
  // one, its members: one sequence, every line of the same fixed height.
  const entries = useMemo(
    () => (list?.kind === "conversations" ? conversationEntries(list, s.expanded, s.filter, s.notedOnly) : []),
    [list, s.expanded, s.filter, s.notedOnly],
  );
  const count = list?.kind === "drafts" ? drafts.length : list?.kind === "conversations" ? entries.length : rows.length;

  const account = s.account;
  const label =
    s.mailboxes?.find((m) => m.slug === s.mailbox)?.label ??
    s.mailbox ??
    "Mailbox";

  const sel = s.message;
  const selDraft = s.draft;
  const selConversation = s.conversation;
  const selectedIndex = useMemo(
    () =>
      list?.kind === "drafts"
        ? drafts.findIndex((d) => d.id === selDraft)
        : list?.kind === "conversations"
          ? entries.findIndex((e) => entryAtCursor(e, selConversation))
          : sel
            ? rows.findIndex((r) => r.message_id === sel.message_id && r.selector === sel.selector)
            : -1,
    [list?.kind, drafts, entries, rows, sel, selDraft, selConversation],
  );
  const tabIndexRow = selectedIndex >= 0 ? selectedIndex : 0;

  const search = s.search;
  // The window shows the selected row whenever a move, a jump or a refocus
  // (`focusSeq`) lands on it; the box holds the search results instead while a search shows.
  const win = useWindow(scrollRef, count, selectedIndex, s.focusSeq, !search && !!list && count > 0);

  const onSelect = useCallback(
    (row: MessageListRow) =>
      dispatch({
        type: "select_message",
        message: { row_id: row.id, message_id: row.message_id, selector: row.selector },
      }),
    [dispatch],
  );
  const onOpen = useCallback(
    (row: MessageListRow) => {
      dispatch({
        type: "select_message",
        message: { row_id: row.id, message_id: row.message_id, selector: row.selector },
        focus: "reader",
      });
      markOpenRead(account ? { account, row_id: row.id } : null, row.flags.seen, dispatch);
    },
    [account, dispatch],
  );
  const onSelectDraft = useCallback((id: string) => dispatch({ type: "select_draft", id }), [dispatch]);
  const mark = useCallback(
    (key: string, range: boolean) => dispatch(range ? { type: "mark_range", key } : { type: "mark_toggle", key }),
    [dispatch],
  );
  const onMark = useCallback(
    (row: MessageListRow, range: boolean) => account && mark(targetKey({ account, row_id: row.id }), range),
    [account, mark],
  );
  const onMarkDraft = useCallback(
    (id: string, range: boolean) => account && mark(targetKey({ account, draft: id }), range),
    [account, mark],
  );
  const onResolveDraft = useCallback(
    (id: string, keep: "local" | "server") => resolveRow(getState(), dispatch, id, keep),
    [dispatch],
  );
  const onToggleFlag = useCallback(
    (row: MessageListRow) =>
      account && runMutation("toggle_flag", [{ account, row_id: row.id }], getState(), dispatch, false),
    [account, dispatch],
  );
  const onToggleRead = useCallback(
    (row: MessageListRow) =>
      account && runMutation("toggle_read", [{ account, row_id: row.id }], getState(), dispatch, false),
    [account, dispatch],
  );
  const onSelectConversation = useCallback(
    (thread_id: string) => dispatch({ type: "select_conversation", thread_id, member: null }),
    [dispatch],
  );
  const onOpenConversation = useCallback(
    (thread_id: string) => {
      const cur = getState();
      const row = cur.messages.data?.kind === "conversations" ? cur.messages.data.rows.find((r) => r.thread_id === thread_id) : undefined;
      if (!row) return;
      // A double-click is Enter: a collapsed conversation of several opens, any other reads.
      if (expandable(row) && !cur.expanded[thread_id]) {
        dispatch({ type: "select_conversation", thread_id, member: null });
        return dispatch({ type: "conversation_expand", thread_id });
      }
      dispatch({ type: "select_conversation", thread_id, member: null, focus: "reader" });
      markOpenRead(account ? { account, row_id: row.latest.id } : null, row.latest.flags.seen, dispatch);
    },
    [account, dispatch],
  );
  const onToggleExpand = useCallback(
    (thread_id: string) =>
      dispatch({ type: getState().expanded[thread_id] ? "conversation_collapse" : "conversation_expand", thread_id }),
    [dispatch],
  );
  const onMarkConversation = useCallback(
    (thread_id: string, range: boolean) => account && mark(threadKey(account, thread_id), range),
    [account, mark],
  );
  // The toggles on a header act on its members here, as the keys do.
  const onToggleFlagConversation = useCallback(
    (row: Conversation) =>
      account && runMutation("toggle_flag", row.member_ids.map((row_id) => ({ account, row_id })), getState(), dispatch, false),
    [account, dispatch],
  );
  const onToggleReadConversation = useCallback(
    (row: Conversation) =>
      account && runMutation("toggle_read", row.member_ids.map((row_id) => ({ account, row_id })), getState(), dispatch, false),
    [account, dispatch],
  );
  const onSelectMember = useCallback(
    (thread_id: string, member: string) => dispatch({ type: "select_conversation", thread_id, member }),
    [dispatch],
  );
  const onOpenMember = useCallback(
    (thread_id: string, member: string) => {
      dispatch({ type: "select_conversation", thread_id, member, focus: "reader" });
      const m = Object.values(getState().expanded)
        .flatMap((e) => e.data?.messages ?? [])
        .find((x) => memberKey(x) === member);
      if (m && !m.draft_id) markOpenRead(account ? { account, row_id: m.id } : null, m.flags.seen, dispatch);
    },
    [account, dispatch],
  );
  const onMarkMember = useCallback(
    (m: ThreadMessage, range: boolean) =>
      account && mark(m.draft_id ? targetKey({ account, draft: m.draft_id }) : targetKey({ account, row_id: m.id }), range),
    [account, mark],
  );
  const mailboxLabel = (slug: string) =>
    slug === "drafts"
      ? "Drafts"
      : (s.mailboxes?.find((m) => m.slug === slug)?.label ?? slug);
  const markedCount = s.marked.keys.size;
  const anyMarked = markedCount > 0;
  const rowKey = (id: number) => targetKey({ account: account ?? "", row_id: id });
  const draftKey = (id: string) => targetKey({ account: account ?? "", draft: id });
  const sending = useMemo(() => sendingKeysOf(s.sends), [s.sends]);

  // The Drafts total counts every file that does not parse, as the sidebar
  // does (PERSO-383); one whose stem is a listed draft's id has no row, since
  // that id would act on the draft, so it is counted as not listed.
  const skipped = list?.kind === "drafts" ? list.listing.skipped.length : 0;
  const unlisted = list?.kind === "drafts" ? skipped - draftItems(list).filter((d) => d.status === "invalid").length : 0;
  const total =
    list?.kind === "messages" || list?.kind === "conversations"
      ? list.total
      : list?.kind === "drafts"
        ? list.listing.drafts.length + skipped
        : null;
  const invalidNote = skipped > 0 ? ` (${skipped} invalid${unlisted > 0 ? `, ${unlisted} not listed` : ""})` : "";
  const noun = list?.kind === "drafts" ? `drafts${invalidNote}` : list?.kind === "conversations" ? "conversations" : "messages";

  /** The row at index `at` of the shown list; `pinned` lays it out of the window's flow. */
  const rowAt = (at: number, pinned: boolean): ReactNode => {
    if (list?.kind === "drafts") {
      const d = drafts[at];
      return (
        <DraftRow
          key={d.id}
          draft={d}
          editing={draftKey(d.id) in s.compose}
          cursor={d.id === s.draft}
          marked={s.marked.keys.has(draftKey(d.id))}
          anyMarked={anyMarked}
          pending={draftKey(d.id) in s.pending}
          sending={sending.has(draftKey(d.id))}
          tabStop={at === tabIndexRow}
          position={at + 1}
          setSize={count}
          pinned={pinned}
          onSelect={onSelectDraft}
          onMark={onMarkDraft}
          onResolve={onResolveDraft}
        />
      );
    }
    if (list?.kind === "conversations") {
      const e = entries[at];
      if (e.kind === "header") {
        const r = e.row;
        return (
          <ConversationRow
            key={`h:${r.thread_id}`}
            row={r}
            expanded={e.expanded}
            expandable={expandable(r)}
            cursor={at === selectedIndex}
            marked={s.marked.keys.has(threadKey(account ?? "", r.thread_id))}
            anyMarked={anyMarked}
            pending={r.member_ids.some((id) => rowKey(id) in s.pending)}
            tabStop={at === tabIndexRow}
            position={at + 1}
            setSize={count}
            pinned={pinned}
            onSelect={onSelectConversation}
            onOpen={onOpenConversation}
            onMark={onMarkConversation}
            onToggleExpand={onToggleExpand}
            onToggleFlag={onToggleFlagConversation}
            onToggleRead={onToggleReadConversation}
          />
        );
      }
      const m = e.member;
      const key = m.draft_id ? draftKey(m.draft_id) : rowKey(m.id);
      const next = entries[at + 1];
      return (
        <ConversationMemberRow
          key={`m:${e.thread_id}:${memberKey(m)}`}
          threadId={e.thread_id}
          member={m}
          memberKey={memberKey(m)}
          mailboxLabel={mailboxLabel(m.mailbox)}
          last={next?.kind !== "member" || next.thread_id !== e.thread_id}
          cursor={at === selectedIndex}
          marked={s.marked.keys.has(key)}
          anyMarked={anyMarked}
          pending={key in s.pending}
          tabStop={at === tabIndexRow}
          position={at + 1}
          setSize={count}
          pinned={pinned}
          onSelect={onSelectMember}
          onOpen={onOpenMember}
          onMark={onMarkMember}
        />
      );
    }
    const r = rows[at];
    return (
      <MessageRow
        key={r.id}
        row={r}
        cursor={at === selectedIndex}
        marked={s.marked.keys.has(rowKey(r.id))}
        anyMarked={anyMarked}
        pending={rowKey(r.id) in s.pending}
        tabStop={at === tabIndexRow}
        position={at + 1}
        setSize={count}
        pinned={pinned}
        onSelect={onSelect}
        onOpen={onOpen}
        onMark={onMark}
        onToggleFlag={onToggleFlag}
        onToggleRead={onToggleRead}
      />
    );
  };

  // The window's rows, and the cursor row when a scroll took the window away
  // from it: the roving tab stop, which may hold the focus, never unmounts.
  const shown: ReactNode[] = [];
  if (list && count > 0) {
    const pinnedAt = tabIndexRow < count && (tabIndexRow < win.start || tabIndexRow >= win.end) ? tabIndexRow : -1;
    if (pinnedAt >= 0 && pinnedAt < win.start) shown.push(rowAt(pinnedAt, true));
    for (let at = win.start; at < win.end; at++) shown.push(rowAt(at, false));
    if (pinnedAt >= win.end) shown.push(rowAt(pinnedAt, true));
  }

  return (
    <section
      aria-label="Message list"
      className="flex h-full min-h-0 min-w-0 flex-col"
      data-pane="list"
      data-focused={focused}
      onFocus={() => dispatch({ type: "pane_focused", pane: "list" })}
    >
      <ListHeader
        title={search ? `Search: ${search.query}` : label}
        tally={total === null ? null : f || s.notedOnly ? `${count} of ${total}` : `${total} ${noun}`}
        search={search}
        filter={s.filter}
        notedOnly={s.notedOnly}
        markedCount={markedCount}
      />

      <div ref={scrollRef} className="min-h-0 flex-1 overflow-y-auto">
        {search ? (
          <SearchResults search={search} />
        ) : s.error && s.refused ? (
          <p role="status" aria-busy="true" className="p-4 text-sm text-muted-foreground">
            Opening {account}: its mail appears once its store is open.
          </p>
        ) : s.error ? (
          <p role="alert" className="p-4 text-sm text-destructive">
            The list did not load: {s.error.message}
          </p>
        ) : !list ? (
          <div aria-busy="true" aria-label="Loading messages" className="flex flex-col gap-2 p-3">
            {Array.from({ length: 8 }, (_, i) => (
              <Skeleton key={i} className="h-12 w-full" />
            ))}
          </div>
        ) : count === 0 ? (
          <p className="p-4 text-sm text-muted-foreground">{s.notedOnly ? "No mail here has a note; f N shows every row." : f ? "Nothing matches the filter." : "This mailbox is empty."}</p>
        ) : (
          <div
            role="listbox"
            aria-multiselectable="true"
            aria-label={`${label} messages`}
            className="relative"
            style={{ paddingTop: win.padTop, paddingBottom: win.padBottom }}
          >
            {shown}
          </div>
        )}
      </div>
    </section>
  );
}

type ListHeaderProps = {
  title: string;
  /** The count beside the title, null while no list shows; a search shows its own. */
  tally: string | null;
  search: AppState["search"];
  filter: string;
  notedOnly: boolean;
  markedCount: number;
};

/**
 * The pane's title, filter field and buttons: a move changes none of its
 * props, so it renders when the list's title, count, filter or marks do.
 */
const ListHeader = memo(function ListHeader({ title, tally, search, filter, notedOnly, markedCount }: ListHeaderProps) {
  const getState = useGetState();
  const dispatch = useDispatch();
  const query = filter.trim();
  const anyMarked = markedCount > 0;
  return (
    <header className="flex shrink-0 flex-col gap-2 border-b border-border px-3 py-2">
      <div className="flex items-baseline justify-between gap-2">
        <h2 className="truncate text-sm font-semibold">{title}</h2>
        {search ? (
          <span className="flex min-w-0 items-center gap-1">
            <SearchOrderButton search={search} onCycle={() => runAction("cycle_search_order", getState(), dispatch)} />
            <span className="shrink-0 text-xs text-muted-foreground tabular-nums">{`${search.hits.length} results`}</span>
          </span>
        ) : tally !== null ? (
          <span className="text-xs text-muted-foreground tabular-nums">{tally}</span>
        ) : null}
      </div>
      <div className="flex items-center gap-1.5">
        <div className="relative min-w-0 flex-1">
          <Search aria-hidden="true" className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
          <Input
            id={FILTER_INPUT_ID}
            type="search"
            value={filter}
            onChange={(e) => dispatch({ type: "filter", text: e.currentTarget.value })}
            onKeyDown={(e) => {
              if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
              e.preventDefault();
              // Enter keeps the filter and hands the keys to the list, as
              // the TUI's `/` field does; a modifier searches instead.
              if (!e.shiftKey && !e.metaKey && !e.ctrlKey) return dispatch({ type: "filter_commit" });
              if (!query) return;
              dispatch({ type: e.shiftKey ? "search_server" : "search_local", query });
            }}
            placeholder="Filter, Cmd+Enter to search  ( / )"
            aria-label="Filter this list: Enter goes to the filtered list, Cmd+Enter searches the account, Shift+Enter searches the server"
            className="h-7 pl-7 text-xs"
          />
        </div>
        {/* With nothing typed and no search shown, the server button opens the form. */}
        <Button
          size="icon-sm"
          variant="outline"
          aria-label="Search server"
          title="Search server (Shift+Enter)"
          onClick={() => runAction("search_server", getState(), dispatch)}
        >
          <Server aria-hidden="true" />
        </Button>
        {/* The noted-only narrowing (PERSO-315), beside the text filter it intersects with. */}
        <Button
          size="icon-sm"
          variant="outline"
          aria-label="Noted mail only"
          aria-pressed={notedOnly}
          title="Show only the mail with a note (f N)"
          onClick={() => runAction("toggle_noted_only", getState(), dispatch)}
        >
          <StickyNote aria-hidden="true" />
        </Button>
        <Button
          size="icon-sm"
          variant="outline"
          aria-label="Server Search form"
          title="Server Search form: from, to, subject, dates (ff)"
          onClick={() => runAction("open_server_search", getState(), dispatch)}
        >
          <SlidersHorizontal aria-hidden="true" />
        </Button>
      </div>
      {/* Mounted with no marks, visually hidden and empty, so the first count is announced. */}
      <div data-slot="marked-bar" className={anyMarked ? "flex items-center gap-2 text-xs" : "sr-only"}>
        <span role="status" data-slot="marked-count" className="flex-1 text-muted-foreground tabular-nums">
          {anyMarked ? `${markedCount} marked` : null}
        </span>
        {anyMarked ? (
          <Button size="xs" variant="ghost" onClick={() => dispatch({ type: "mark_clear" })} title="Clear marks (Esc)">
            <X aria-hidden="true" />
            Clear marks
          </Button>
        ) : null}
      </div>
      {search ? (
        <SearchStatusBar
          search={search}
          onCancel={() => runAction("cancel_search", getState(), dispatch)}
          onServer={() => runAction("search_server", getState(), dispatch)}
          onExit={() => dispatch({ type: "exit_search" })}
        />
      ) : null}
    </header>
  );
});
