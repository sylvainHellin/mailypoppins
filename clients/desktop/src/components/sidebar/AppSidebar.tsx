import { useCallback, useMemo } from "react";
import { CircleUser, Mail } from "lucide-react";
import { Sidebar, SidebarContent, SidebarFooter, SidebarHeader, SidebarSeparator } from "@/components/ui/sidebar";
import { AccountGroup, type SidebarMailbox } from "@/components/sidebar/AccountGroup";
import { ViewEntries } from "@/components/sidebar/ViewEntries";
import { kindOfRole } from "@/components/sidebar/icons";
import { deepEqual, useAppSelector, useDispatch, useGetState } from "@/app/store";
import { usePaneFocused } from "@/hooks/use-pane-focused";
import { accountExpanded, accountNames, type AppState, type View } from "@/app/state";
import type { AccountState, GivenUpMessage, SyncHealthState } from "@/protocol/types";
import { outboxSummary, type OutboxSummary } from "@/app/outbox";
import { installUpdate, updateEntryLabel } from "@/app/updates";
import { loginRejected } from "@/app/health";
import { syncFailureOf } from "@/app/syncHealth";

export type AccountView = {
  name: string;
  runtime: AccountState;
  health: SyncHealthState;
  /** The messages the sync has given up on (PERSO-334). */
  givenUp: GivenUpMessage[];
  /** The server rejected one of the account's logins (PERSO-296), as `account.credentials` last said. */
  loginRejected: boolean;
  /** Why the last sync failed, or null. */
  syncFailure: string | null;
  outbox: OutboxSummary;
  mailboxes: SidebarMailbox[] | null;
  /** The inbox's unread count, the account's new mail; null before its mailboxes are known. */
  inboxUnread: number | null;
};

export function sidebarModel(s: AppState): AccountView[] {
  return accountNames(s).map((name) => {
    const info = s.accounts.data?.find((a) => a.name === name);
    const snap = s.bootstrap?.snapshot.accounts.find((a) => a.name === name);
    const listing = s.mailboxes[name]?.data;
    const mailboxes: SidebarMailbox[] | null = listing
      ? listing.mailboxes.map((m) => ({ slug: m.slug, label: m.label, kind: m.kind, unread: m.unread, total: m.total }))
      : (s.bootstrap?.snapshot.mailboxes[name]?.map((m) => ({
          slug: m.slug,
          label: m.label,
          kind: kindOfRole(m.role),
          unread: m.unread,
          total: m.total,
        })) ?? null);
    return {
      name,
      runtime: info?.runtime_state ?? snap?.state ?? "opening",
      health: info?.sync_health ?? snap?.sync_health.state ?? "unknown",
      givenUp: snap?.sync_health.given_up ?? [],
      loginRejected: loginRejected(s, name) !== null,
      // A rejected login has its own warning, which says what to do about it.
      syncFailure: loginRejected(s, name) === null ? syncFailureOf(s, name) : null,
      // The listing once this window read it, which moves on every
      // invalidation; `list_accounts` only moves on a bootstrap.
      outbox: outboxSummary(s, name),
      mailboxes,
      inboxUnread: mailboxes ? (mailboxes.find((m) => m.kind === "inbox")?.unread ?? 0) : null,
    };
  });
}

/** What the sidebar shows: it renders when this changes, compared by value. */
function sidebarSlice(s: AppState) {
  const model = sidebarModel(s);
  return {
    model,
    expanded: model.map((a) => accountExpanded(s, a.name)),
    view: s.view,
    sidebarCursor: s.sidebarCursor,
    account: s.selection.account,
    mailbox: s.selection.mailbox,
    outboxAccount: s.outboxView?.account ?? null,
    outboxShown: s.outboxView !== null,
    update: s.update,
    profile: s.version?.profile ?? null,
  };
}

export function AppSidebar({ collapsible }: { collapsible: "icon" | "none" }) {
  const s = useAppSelector(sidebarSlice, deepEqual);
  const getState = useGetState();
  const dispatch = useDispatch();
  const focused = usePaneFocused("sidebar");
  const onSelect = useCallback(
    (account: string, slug: string) => dispatch({ type: "select_mailbox", account, slug, focus: "list" }),
    [dispatch],
  );
  const onOpenOutbox = useCallback((account: string) => dispatch({ type: "open_outbox", account }), [dispatch]);
  const onToggle = useCallback((account: string) => dispatch({ type: "toggle_account_expanded", account }), [dispatch]);
  const onOpenView = useCallback((view: Exclude<View, "mail">) => dispatch({ type: "switch_view", view }), [dispatch]);
  const onActivity = useCallback(() => dispatch({ type: "overlay", overlay: "activity" }), [dispatch]);
  // Outside Mail no mailbox is the current page, and the digits jump nowhere.
  const mail = s.view === "mail";
  const cursor = s.sidebarCursor ?? (s.account && s.mailbox ? { account: s.account, slug: s.mailbox } : null);
  const selectedAccount = s.account;
  const selected = useMemo(() => ({ account: s.account, mailbox: s.mailbox }), [s.account, s.mailbox]);
  const updateLabel = updateEntryLabel(s.update);
  const update = updateLabel
    ? { label: updateLabel, restart: s.update.kind === "installed", onChoose: () => void installUpdate(getState(), dispatch) }
    : null;
  const profile = s.profile;
  return (
    <Sidebar variant="inset" collapsible={collapsible} className={collapsible === "none" ? "w-full" : undefined}>
      {/* The window has no title bar (PERSO-97): the header moves it. */}
      <SidebarHeader data-tauri-drag-region="deep">
        <div className="flex h-8 items-center gap-2 px-2 text-sm font-semibold">
          <Mail className="size-4 shrink-0 text-link" aria-hidden="true" />
          <span className="truncate group-data-[collapsible=icon]:sr-only">mailypoppins</span>
        </div>
      </SidebarHeader>
      <SidebarSeparator />
      <SidebarContent>
        <nav
          aria-label="Accounts and mailboxes"
          data-pane="sidebar"
          data-focused={focused}
          className="flex min-h-0 flex-1 flex-col"
          onFocus={() => dispatch({ type: "pane_focused", pane: "sidebar" })}
        >
          {s.model.map((a, i) => (
            <AccountGroup
              key={a.name}
              name={a.name}
              runtime={a.runtime}
              health={a.health}
              givenUp={a.givenUp}
              syncFailure={a.syncFailure}
              outbox={a.outbox}
              outboxOpen={s.outboxAccount === a.name}
              outboxShown={s.outboxShown}
              mailShown={mail}
              onOpenOutbox={onOpenOutbox}
              mailboxes={a.mailboxes}
              inboxUnread={a.inboxUnread}
              expanded={s.expanded[i]}
              onToggle={onToggle}
              selected={selected}
              cursor={cursor}
              digits={mail && a.name === selectedAccount}
              onSelect={onSelect}
            />
          ))}
          <ViewEntries current={s.view} onOpen={onOpenView} onActivity={onActivity} update={update} />
        </nav>
      </SidebarContent>
      {/* The profile the app runs on (PERSO-176): the Mac hides the title
          bar that names it elsewhere, and the demo must not pass for the
          real mailbox. Nothing on the default profile. */}
      {profile && (
        <SidebarFooter>
          <div
            data-testid="sidebar-profile"
            title={`Running on profile ${profile}`}
            className="flex h-6 items-center gap-2 px-2 text-xs font-semibold text-warning"
          >
            <CircleUser className="size-4 shrink-0" aria-hidden="true" />
            <span className="truncate group-data-[collapsible=icon]:sr-only">profile {profile}</span>
          </div>
        </SidebarFooter>
      )}
    </Sidebar>
  );
}
