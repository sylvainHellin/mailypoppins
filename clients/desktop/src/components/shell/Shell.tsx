import { useEffect, useLayoutEffect, type RefObject } from "react";
import type { ListGeometry } from "@/app/actions";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { AppSidebar } from "@/components/sidebar/AppSidebar";
import { MessageListPane } from "@/components/list/MessageListPane";
import { lazyView } from "@/components/shell/lazy";
import { useFocusLoaded } from "@/components/views/focusLoaded";
import { ViewLoading } from "@/components/views/ViewLoading";
import { ReaderPane } from "@/components/reader/ReaderPane";
import { NarrowBar } from "@/components/shell/NarrowBar";
import { Splitter } from "@/components/shell/Splitter";
import { StatusRegion } from "@/components/shell/StatusRegion";
import { ActivityStack } from "@/components/mutations/ActivityStack";
import { EditingBanner } from "@/components/compose/EditingBanner";
import { ViewHost } from "@/components/views/ViewHost";
import { AgentSlot, AgentTab } from "@/components/notes/AgentPanel";
import { VIEW_TITLES } from "@/app/views";
import { useAppSelector, useDispatch } from "@/app/store";
import { listWidthFor, useWidth } from "@/app/layout";
import { LIST_WIDTH_MIN, type AppState, type Pane } from "@/app/state";

// The outbox view is its own chunk (components/shell/lazy.tsx).
const OutboxView = lazyView(
  () => import("@/components/outbox/OutboxView").then((m) => m.OutboxView),
  <ViewLoading label="outbox" />,
);
// So are the banners a session seldom shows, mounted only while they show and
// loaded only then: the idle preload would add their files' preload links to
// every session's page. They take no focus, so the keys typed meanwhile go on.
const BANNER = { preload: false, holdsKeys: false };
const ConfigProblemBanner = lazyView(() => import("@/components/settings/ConfigProblemBanner").then((m) => m.ConfigProblemBanner), null, BANNER);
const ReminderBanner = lazyView(() => import("@/components/reminders/ReminderBanner").then((m) => m.ReminderBanner), null, BANNER);

/**
 * Move DOM focus to the focused pane's roving item when the model asks. A
 * pane whose rows are still loading, such as the Inbox a new-mail
 * notification opens (PERSO-305), has none yet: the focus waits on the
 * pane's first control and moves to the roving item once it renders, unless
 * the focus went elsewhere in the meantime.
 */
function useFocusFollow(focus: Pane, seq: number): void {
  useEffect(() => {
    if (seq === 0) return;
    const pane = document.querySelector<HTMLElement>(`[data-pane="${focus}"]`);
    if (!pane) return;
    const show = (target: HTMLElement) => {
      if (document.activeElement !== target) target.focus({ preventScroll: false });
      target.scrollIntoView?.({ block: "nearest" });
    };
    const roving = () => pane.querySelector<HTMLElement>('[data-roving="active"]');
    const found = roving();
    if (found) return show(found);
    const fallback = pane.querySelector<HTMLElement>('[tabindex="0"], button:not([disabled])');
    if (fallback) show(fallback);
    const observer = new MutationObserver(() => {
      const waiting = document.activeElement === fallback || document.activeElement === document.body;
      if (!waiting) return observer.disconnect();
      const item = roving();
      if (!item) return;
      observer.disconnect();
      show(item);
    });
    observer.observe(pane, { subtree: true, childList: true, attributes: true, attributeFilter: ["data-roving"] });
    return () => observer.disconnect();
  }, [focus, seq]);
}

/** Follows the model's focus requests; its own component, so a move renders it and not the shell. */
function FocusFollow() {
  const { focus, focusSeq } = useAppSelector((s) => ({ focus: s.focus, focusSeq: s.focusSeq }));
  useFocusFollow(focus, focusSeq);
  return null;
}

/** What the shell lays out: the panes shown and their widths. */
function shellSlice(s: AppState) {
  return {
    focus: s.focus,
    layout: s.layout,
    zoomed: s.zoomed,
    view: s.view,
    outboxView: s.outboxView !== null,
    agentShown: s.agent?.shown ?? false,
    listWidth: s.prefs.listWidth,
    sidebarCollapsed: s.prefs.sidebarCollapsed,
    configProblem: s.configProblem !== null,
    reminders: (s.reminders.data?.length ?? 0) > 0,
  };
}

/**
 * The inset shell. Wide: sidebar, list, reader. Medium: the sidebar is an
 * icon rail. Narrow: one of the three at a time, the focused one. Outside
 * Mail one full-pane view stands for the list and the reader.
 */
export function Shell({ listGeometry }: { listGeometry?: RefObject<ListGeometry | null> }) {
  const dispatch = useDispatch();
  const s = useAppSelector(shellSlice);
  const onViewLoaded = useFocusLoaded();
  const [panesRef, paneWidth] = useWidth();
  const list = listWidthFor(s.listWidth, paneWidth);
  useLayoutEffect(() => {
    if (listGeometry) listGeometry.current = { width: list.width, max: list.max };
  }, [listGeometry, list.width, list.max]);

  const layout = s.layout;
  const narrow = layout === "narrow";
  const sidebarOpen = layout === "wide" && !s.sidebarCollapsed;
  const showList = narrow ? s.focus === "list" : !(s.zoomed && s.focus === "reader");
  const showReader = narrow ? s.focus === "reader" : !(s.zoomed && s.focus === "list");
  const showSidebar = !narrow || s.focus === "sidebar";
  const view = s.view === "mail" ? null : s.view;

  return (
    <SidebarProvider
      open={sidebarOpen}
      onOpenChange={(open) => layout === "wide" && dispatch({ type: "set_sidebar_open", open })}
      className="h-svh overflow-hidden"
      data-layout={layout}
      // The canvas around the inset card (its 8 px margin) moves the window,
      // which has no title bar (PERSO-97); only a press on the canvas itself.
      data-tauri-drag-region=""
    >
      {narrow && showSidebar ? (
        <div className="flex min-w-0 flex-1 flex-col bg-sidebar">
          <StatusRegion />
          <AppSidebar collapsible="none" />
        </div>
      ) : showSidebar ? (
        <AppSidebar collapsible="icon" />
      ) : null}
      {narrow && s.focus === "sidebar" ? null : (
        <SidebarInset className="min-h-0 min-w-0 overflow-hidden">
          <StatusRegion />
          {s.configProblem ? <ConfigProblemBanner /> : null}
          {s.reminders ? <ReminderBanner /> : null}
          <EditingBanner />
          {narrow ? (
            <NarrowBar view={view ? "list" : s.focus} title={view ? VIEW_TITLES[view] : undefined} onUp={() => dispatch({ type: "up" })} />
          ) : null}
          <div ref={panesRef} className="flex min-h-0 flex-1" data-panes="">
            {view ? (
              <div className="min-h-0 min-w-0 flex-1">
                <ViewHost view={view} />
              </div>
            ) : null}
            {!view && showList ? (
              <div
                className="min-h-0 min-w-0 shrink-0"
                style={narrow || !showReader ? { flex: "1 1 auto" } : { width: list.width }}
              >
                {s.outboxView ? <OutboxView onLoaded={onViewLoaded} /> : <MessageListPane />}
              </div>
            ) : null}
            {!view && showList && showReader && !narrow ? (
              <Splitter
                value={list.width}
                min={LIST_WIDTH_MIN}
                max={list.max}
                onChange={(px) => dispatch({ type: "set_list_width", px: Math.min(px, list.max) })}
                label="Resize the message list"
              />
            ) : null}
            {!view && showReader ? (
              <div className="min-h-0 min-w-0 flex-1">
                <ReaderPane />
              </div>
            ) : null}
            {/* The agent the notes went to (PERSO-315), to the right of the reader. */}
            {!view && showReader && !narrow && s.agentShown ? <AgentSlot /> : null}
            {!view && showReader && !narrow ? <AgentTab /> : null}
          </div>
        </SidebarInset>
      )}
      <ActivityStack />
      <FocusFollow />
    </SidebarProvider>
  );
}
