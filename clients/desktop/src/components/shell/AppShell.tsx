import { useCallback, useEffect, useMemo, useRef, type ComponentType, type RefObject } from "react";
import { Shell } from "@/components/shell/Shell";
import { ConnectingScreen } from "@/components/screens/ConnectingScreen";
import { PrefixPopup } from "@/components/palette/PrefixPopup";
import { lazyComponent, lazyOverlay, lazyView, usePreloadWhenIdle } from "@/components/shell/lazy";
import { TerminalHost, TerminalSlotProvider } from "@/components/compose/TerminalHost";
import { AgentHost, AgentSlotProvider } from "@/components/notes/AgentPanel";
import { SignInCancel } from "@/components/settings/SignInCancel";
import { MENU_ACTIONS, runDialog, useRunAction, type ListGeometry } from "@/app/actions";
import { useCloseGuard } from "@/app/compose";
import { useBoot, useDataSync, useVersionInfo } from "@/app/data";
import { useLayout } from "@/app/layout";
import { useStoredTheme } from "@/app/theme";
import { hiddenPaletteRows, useStoredReaderMode } from "@/app/readerMode";
import { useStoredTerminalFont } from "@/app/terminalFont";
import { updatePaletteEntries, useUpdateEvents } from "@/app/updates";
import { screenFor, type AppState } from "@/app/state";
import { useAppSelector, useAppState, useDispatch, useGetState } from "@/app/store";
import type { ActionId } from "@/keymap/catalog";
import { useKeymap } from "@/keymap/useKeymap";
import * as cmd from "@/lib/commands";
import { asGuiError } from "@/lib/gui-types";

// What the first screen does not show loads on demand (components/shell/lazy.tsx).
const RestartDaemonDialog = lazyOverlay(() => import("@/components/screens/RestartDaemonDialog").then((m) => m.RestartDaemonDialog));
const CommandPalette = lazyOverlay(() => import("@/components/palette/CommandPalette").then((m) => m.CommandPalette));
const KeyHelp = lazyOverlay(() => import("@/components/palette/KeyHelp").then((m) => m.KeyHelp));
const InterceptedLinksDialog = lazyOverlay(() => import("@/components/reader/InterceptedLinksDialog").then((m) => m.InterceptedLinksDialog));
const ConfirmMutationDialog = lazyOverlay(() => import("@/components/mutations/ConfirmMutationDialog").then((m) => m.ConfirmMutationDialog));
const MovePicker = lazyOverlay(() => import("@/components/mutations/MovePicker").then((m) => m.MovePicker));
const ComposeWizard = lazyOverlay(() => import("@/components/compose/ComposeWizard").then((m) => m.ComposeWizard));
const AttachmentsDialog = lazyOverlay(() => import("@/components/attachments/AttachmentsDialog").then((m) => m.AttachmentsDialog));
const AccountPicker = lazyOverlay(() => import("@/components/sidebar/AccountPicker").then((m) => m.AccountPicker));
const FolderPicker = lazyOverlay(() => import("@/components/sidebar/FolderPicker").then((m) => m.FolderPicker));
const RsvpDialog = lazyOverlay(() => import("@/components/calendar/RsvpDialog").then((m) => m.RsvpDialog));
const NewEventDialog = lazyOverlay(() => import("@/components/calendar/NewEventDialog").then((m) => m.NewEventDialog));
const EventRemoveDialog = lazyOverlay(() => import("@/components/calendar/EventRemoveDialog").then((m) => m.EventRemoveDialog));
const EventScopeDialog = lazyOverlay(() => import("@/components/calendar/EventScopeDialog").then((m) => m.EventScopeDialog));
const NewInvitationDialog = lazyOverlay(() => import("@/components/calendar/NewInvitationDialog").then((m) => m.NewInvitationDialog));
const ServerSearchDialog = lazyOverlay(() => import("@/components/search/ServerSearchDialog").then((m) => m.ServerSearchDialog));
const SignaturesDialog = lazyOverlay(() => import("@/components/signatures/SignaturesDialog").then((m) => m.SignaturesDialog));
const BlockSenderDialog = lazyOverlay(() => import("@/components/senders/BlockSenderDialog").then((m) => m.BlockSenderDialog));
const BlockedSendersDialog = lazyOverlay(() => import("@/components/senders/BlockedSendersDialog").then((m) => m.BlockedSendersDialog));
const NotePromptDialog = lazyOverlay(() => import("@/components/notes/NotePromptDialog").then((m) => m.NotePromptDialog));
const NotesListDialog = lazyOverlay(() => import("@/components/notes/NotesListDialog").then((m) => m.NotesListDialog));
const ActivityLogDialog = lazyOverlay(() => import("@/components/activity/ActivityLogDialog").then((m) => m.ActivityLogDialog));
const PasswordDialog = lazyOverlay(() => import("@/components/settings/PasswordDialog").then((m) => m.PasswordDialog));
const AccountWizard = lazyOverlay(() => import("@/components/settings/AccountWizard").then((m) => m.AccountWizard));
const DeviceCodeDialog = lazyOverlay(() => import("@/components/settings/DeviceCodeDialog").then((m) => m.DeviceCodeDialog));
// The setup screen's own chunk is small, but it holds the account wizard
// (AccountWizardForm), which an eager import would pull into the entry: the
// connecting screen stays up while it loads.
const SetupScreen = lazyView(
  () => import("@/components/screens/SetupScreen").then((m) => m.SetupScreen),
  <ConnectingScreen reason={null} />,
);
// The failure screens show only when the daemon cannot be reached or runs
// another version; the connecting screen stays up while one loads, and the
// idle preload leaves them out (the files are local, so the load is quick).
const DaemonUnavailableScreen = lazyView(
  () => import("@/components/screens/DaemonUnavailableScreen").then((m) => m.DaemonUnavailableScreen),
  <ConnectingScreen reason={null} />,
  { preload: false },
);
const VersionMismatchScreen = lazyView(
  () => import("@/components/screens/VersionMismatchScreen").then((m) => m.VersionMismatchScreen),
  <ConnectingScreen reason={null} />,
  { preload: false },
);
// It reads its overlay from the store; `open` only tells the wrapper when to load it.
const ComposeLeaveDialog = lazyComponent<{ open: boolean }>(
  () => import("@/components/compose/ComposeLeaveDialog").then((m) => m.ComposeLeaveDialog as ComponentType<{ open: boolean }>),
  (p) => p.open,
);

/**
 * The root: boot, loaders, keyboard, and the screen the connection calls for.
 * It reads no state itself: each part below subscribes to the slice it shows
 * (app/store.tsx), so a cursor move renders none of the closed dialogs.
 */
export function AppShell() {
  const dispatch = useDispatch();
  const getState = useGetState();
  // What the Shell draws, so Widen and Narrow list step from it.
  const listGeometry = useRef<ListGeometry | null>(null);
  const run = useRunAction(getState, dispatch, listGeometry);

  const onMenu = useCallback(
    (id: string) => {
      const action = MENU_ACTIONS[id];
      if (action) run(action);
    },
    [run],
  );
  useBoot(dispatch, onMenu);
  useStoredTheme(dispatch);
  useStoredReaderMode(dispatch);
  useStoredTerminalFont(dispatch);
  useKeymap(getState, dispatch);
  useCloseGuard(getState, dispatch);
  usePreloadWhenIdle();
  const checkUpdates = useCallback(() => run("check_updates"), [run]);
  useUpdateEvents(dispatch, checkUpdates);

  const layout = useLayout();
  useEffect(() => dispatch({ type: "set_layout", layout }), [layout, dispatch]);

  // The embedded editors and the agent live beside the body, so a screen
  // change never unmounts one (components/compose/TerminalHost.tsx).
  return (
    <TerminalSlotProvider>
      <AgentSlotProvider>
        <DataSync />
        <SignInCancel />
        <Screen listGeometry={listGeometry} />
        <TerminalHost />
        <AgentHost />
        <PrefixPopup />
        <Overlays run={run} />
      </AgentSlotProvider>
    </TerminalSlotProvider>
  );
}

/** The reads the state calls for; it renders nothing, and on every change. */
function DataSync() {
  const s = useAppState();
  const dispatch = useDispatch();
  useVersionInfo(s, dispatch);
  useDataSync(s, dispatch);
  return null;
}

/** What `Screen` reads: the screen and what its failure and setup screens show. */
function screenSlice(s: AppState) {
  const connection = s.connection;
  return {
    screen: screenFor(s),
    failed: connection.state === "failed" ? connection.error : null,
    reconnecting: connection.state === "reconnecting" ? connection.reason : null,
    version: s.version,
    configPath: s.config.data?.path ?? "",
  };
}

/** The screen the connection calls for: the shell, the setup screen or a connection screen. */
function Screen({ listGeometry }: { listGeometry: RefObject<ListGeometry | null> }) {
  const dispatch = useDispatch();
  const { screen, failed, reconnecting, version, configPath } = useAppSelector(screenSlice);
  const restartAsked = useCallback(() => dispatch({ type: "overlay", overlay: "restart" }), [dispatch]);
  const retry = useCallback(() => {
    cmd.retryConnect().catch((e: unknown) => dispatch({ type: "error", error: asGuiError(e) }));
  }, [dispatch]);
  if (screen === "unavailable" && failed) {
    return <DaemonUnavailableScreen error={failed} onRetry={retry} onRestart={restartAsked} />;
  }
  if (screen === "version_mismatch" && failed) {
    return <VersionMismatchScreen error={failed} version={version} onRestart={restartAsked} />;
  }
  if (screen === "connecting") return <ConnectingScreen reason={reconnecting} />;
  if (screen === "setup") return <SetupScreen path={configPath} />;
  return <Shell listGeometry={listGeometry} />;
}

/** What `Overlays` reads: the open overlay and the dialog it shows, and the palette's rows. */
function overlaySlice(s: AppState) {
  const o = s.overlay;
  return {
    overlay: o,
    dialog: o === "mutation" ? s.dialog : null,
    composeDialog: o === "compose" ? s.composeDialog : null,
    attachDialog: o === "attachments" ? s.attachDialog : null,
    rsvpDialog: o === "rsvp" ? s.rsvpDialog : null,
    inviteDialog: o === "invite" ? s.inviteDialog : null,
    eventDialog: o === "event" ? s.eventDialog : null,
    eventRemoveDialog: o === "event_remove" ? s.eventRemoveDialog : null,
    eventScopeDialog: o === "event_scope" ? s.eventScopeDialog : null,
    serverSearchDialog: o === "server_search" ? s.serverSearchDialog : null,
    signaturesDialog: o === "signatures" ? s.signaturesDialog : null,
    blockDialog: o === "block_sender" ? s.blockDialog : null,
    notePrompt: o === "note_prompt" ? s.notePrompt : null,
    passwordDialog: o === "password" ? s.passwordDialog : null,
    accountWizard: o === "account_wizard" ? s.accountWizard : null,
    update: s.update,
    hiddenRows: hiddenPaletteRows(s),
    paletteRecent: s.prefs.paletteRecent,
  };
}

/** The dialogs, each rendered only while it is open or closing (components/shell/lazy.tsx). */
function Overlays({ run }: { run: (id: ActionId) => void }) {
  const dispatch = useDispatch();
  const getState = useGetState();
  const o = useAppSelector(overlaySlice);
  const updateRows = useMemo(() => updatePaletteEntries(o.update), [o.update]);
  // A palette run leads its search's equal matches from then on.
  const runFromPalette = (id: ActionId) => {
    dispatch({ type: "palette_ran", id });
    run(id);
  };
  const restart = useCallback(() => {
    cmd.restartDaemon().catch((e: unknown) => {
      const err = asGuiError(e);
      dispatch({ type: "error", error: err });
      dispatch({ type: "notice", text: `The restart failed: ${err.message}` });
    });
  }, [dispatch]);
  const close = (open: boolean) => {
    if (!open) dispatch({ type: "overlay", overlay: null });
  };
  const confirm = () => {
    const s = getState();
    if (s.dialog) runDialog(s.dialog, dispatch, undefined, s.compose);
  };
  const pick = (slug: string) => {
    const dialog = getState().dialog;
    if (dialog) runDialog(dialog, dispatch, slug);
  };
  const overlay = o.overlay;
  return (
    <>
      <CommandPalette
        open={overlay === "palette"}
        onOpenChange={close}
        onRun={runFromPalette}
        extra={updateRows}
        hidden={o.hiddenRows}
        recent={o.paletteRecent}
      />
      <KeyHelp open={overlay === "help"} onOpenChange={close} />
      <RestartDaemonDialog open={overlay === "restart"} onOpenChange={close} onConfirm={restart} />
      <InterceptedLinksDialog open={overlay === "intercepted"} onOpenChange={close} />
      <ConfirmMutationDialog dialog={o.dialog && o.dialog.kind !== "move" ? o.dialog : null} onOpenChange={close} onConfirm={confirm} />
      <MovePicker dialog={o.dialog?.kind === "move" ? o.dialog : null} onOpenChange={close} onPick={pick} />
      <ComposeWizard dialog={o.composeDialog} onOpenChange={close} />
      <AttachmentsDialog dialog={o.attachDialog} onOpenChange={close} />
      <AccountPicker open={overlay === "account_picker"} onOpenChange={close} />
      <FolderPicker open={overlay === "folder_picker"} onOpenChange={close} />
      <RsvpDialog dialog={o.rsvpDialog} onOpenChange={close} />
      <NewInvitationDialog dialog={o.inviteDialog} onOpenChange={close} />
      <NewEventDialog dialog={o.eventDialog} onOpenChange={close} />
      <EventRemoveDialog dialog={o.eventRemoveDialog} onOpenChange={close} />
      <EventScopeDialog dialog={o.eventScopeDialog} onOpenChange={close} />
      <ServerSearchDialog dialog={o.serverSearchDialog} onOpenChange={close} />
      <SignaturesDialog dialog={o.signaturesDialog} onOpenChange={close} />
      <BlockSenderDialog dialog={o.blockDialog} onOpenChange={close} />
      <BlockedSendersDialog open={overlay === "blocked_senders"} onOpenChange={close} />
      <NotePromptDialog prompt={o.notePrompt} />
      <NotesListDialog open={overlay === "notes"} onOpenChange={close} />
      <ActivityLogDialog open={overlay === "activity"} onOpenChange={close} />
      <PasswordDialog dialog={o.passwordDialog} onOpenChange={close} />
      <AccountWizard dialog={o.accountWizard} onOpenChange={close} />
      <DeviceCodeDialog open={overlay === "device_code"} />
      <ComposeLeaveDialog open={overlay === "compose_leave"} />
    </>
  );
}
