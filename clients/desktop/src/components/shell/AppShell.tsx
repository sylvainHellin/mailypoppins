import { useCallback, useEffect, useMemo, useRef, type ComponentType } from "react";
import { Shell } from "@/components/shell/Shell";
import { ConnectingScreen } from "@/components/screens/ConnectingScreen";
import { DaemonUnavailableScreen } from "@/components/screens/DaemonUnavailableScreen";
import { VersionMismatchScreen } from "@/components/screens/VersionMismatchScreen";
import { PrefixPopup } from "@/components/palette/PrefixPopup";
import { lazyComponent, lazyOverlay, lazyView, usePreloadWhenIdle } from "@/components/shell/lazy";
import { TerminalHost, TerminalSlotProvider } from "@/components/compose/TerminalHost";
import { AgentHost, AgentSlotProvider } from "@/components/notes/AgentPanel";
import { MENU_ACTIONS, runDialog, useRunAction, type ListGeometry } from "@/app/actions";
import { useCloseGuard } from "@/app/compose";
import { useBoot, useDataSync, useVersionInfo } from "@/app/data";
import { useLayout } from "@/app/layout";
import { useStoredTheme } from "@/app/theme";
import { hiddenPaletteRows, useStoredReaderMode } from "@/app/readerMode";
import { useStoredTerminalFont } from "@/app/terminalFont";
import { updatePaletteEntries, useUpdateEvents } from "@/app/updates";
import { screenFor } from "@/app/state";
import { useAppState, useDispatch } from "@/app/store";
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
// It reads its overlay from the store; `open` only tells the wrapper when to load it.
const ComposeLeaveDialog = lazyComponent<{ open: boolean }>(
  () => import("@/components/compose/ComposeLeaveDialog").then((m) => m.ComposeLeaveDialog as ComponentType<{ open: boolean }>),
  (p) => p.open,
);

/** The root: boot, loaders, keyboard, and the screen the connection calls for. */
export function AppShell() {
  const s = useAppState();
  const dispatch = useDispatch();
  // What the Shell draws, so Widen and Narrow list step from it.
  const listGeometry = useRef<ListGeometry | null>(null);
  const run = useRunAction(s, dispatch, listGeometry);

  const onMenu = useCallback(
    (id: string) => {
      const action = MENU_ACTIONS[id];
      if (action) run(action);
    },
    [run],
  );
  useBoot(dispatch, onMenu);
  useVersionInfo(s, dispatch);
  useStoredTheme(dispatch);
  useStoredReaderMode(dispatch);
  useStoredTerminalFont(dispatch);
  useDataSync(s, dispatch);
  useKeymap(s, dispatch);
  useCloseGuard(s, dispatch);
  usePreloadWhenIdle();
  const checkUpdates = useCallback(() => run("check_updates"), [run]);
  useUpdateEvents(dispatch, checkUpdates);
  const updateRows = useMemo(() => updatePaletteEntries(s.update), [s.update]);
  const hiddenRows = hiddenPaletteRows(s);
  // A palette run leads its search's equal matches from then on.
  const runFromPalette = (id: ActionId) => {
    dispatch({ type: "palette_ran", id });
    run(id);
  };

  const layout = useLayout();
  useEffect(() => dispatch({ type: "set_layout", layout }), [layout, dispatch]);

  const restart = useCallback(() => {
    cmd.restartDaemon().catch((e: unknown) => {
      const err = asGuiError(e);
      dispatch({ type: "error", error: err });
      dispatch({ type: "notice", text: `The restart failed: ${err.message}` });
    });
  }, [dispatch]);
  const retry = useCallback(() => {
    cmd.retryConnect().catch((e: unknown) => dispatch({ type: "error", error: asGuiError(e) }));
  }, [dispatch]);
  const askRestart = useCallback(() => dispatch({ type: "overlay", overlay: "restart" }), [dispatch]);

  const screen = screenFor(s);
  let body;
  if (screen === "unavailable" && s.connection.state === "failed") {
    body = <DaemonUnavailableScreen error={s.connection.error} onRetry={retry} onRestart={askRestart} />;
  } else if (screen === "version_mismatch" && s.connection.state === "failed") {
    body = <VersionMismatchScreen error={s.connection.error} version={s.version} onRestart={askRestart} />;
  } else if (screen === "connecting") {
    body = <ConnectingScreen reason={s.connection.state === "reconnecting" ? s.connection.reason : null} />;
  } else if (screen === "setup") {
    body = <SetupScreen path={s.config.data?.path ?? ""} />;
  } else {
    body = <Shell listGeometry={listGeometry} />;
  }

  const close = (open: boolean) => {
    if (!open) dispatch({ type: "overlay", overlay: null });
  };
  // The embedded editors and the agent live beside the body, so a screen
  // change never unmounts one (components/compose/TerminalHost.tsx).
  return (
    <TerminalSlotProvider>
      <AgentSlotProvider>
        {body}
        <TerminalHost />
        <AgentHost />
        <PrefixPopup state={s} />
        <CommandPalette
          open={s.overlay === "palette"}
          onOpenChange={close}
          onRun={runFromPalette}
          extra={updateRows}
          hidden={hiddenRows}
          recent={s.prefs.paletteRecent}
        />
        <KeyHelp open={s.overlay === "help"} onOpenChange={close} />
        <RestartDaemonDialog open={s.overlay === "restart"} onOpenChange={close} onConfirm={restart} />
        <InterceptedLinksDialog open={s.overlay === "intercepted"} onOpenChange={close} />
        <ConfirmMutationDialog
          dialog={s.overlay === "mutation" && s.dialog && s.dialog.kind !== "move" ? s.dialog : null}
          onOpenChange={close}
          onConfirm={() => s.dialog && runDialog(s.dialog, dispatch, undefined, s.compose)}
        />
        <MovePicker
          state={s}
          dialog={s.overlay === "mutation" && s.dialog?.kind === "move" ? s.dialog : null}
          onOpenChange={close}
          onPick={(slug) => s.dialog && runDialog(s.dialog, dispatch, slug)}
        />
        <ComposeWizard dialog={s.overlay === "compose" ? s.composeDialog : null} onOpenChange={close} />
        <AttachmentsDialog dialog={s.overlay === "attachments" ? s.attachDialog : null} onOpenChange={close} />
        <AccountPicker open={s.overlay === "account_picker"} onOpenChange={close} />
        <FolderPicker open={s.overlay === "folder_picker"} onOpenChange={close} />
        <RsvpDialog dialog={s.overlay === "rsvp" ? s.rsvpDialog : null} onOpenChange={close} />
        <NewInvitationDialog dialog={s.overlay === "invite" ? s.inviteDialog : null} onOpenChange={close} />
        <NewEventDialog dialog={s.overlay === "event" ? s.eventDialog : null} onOpenChange={close} />
        <EventRemoveDialog dialog={s.overlay === "event_remove" ? s.eventRemoveDialog : null} onOpenChange={close} />
        <EventScopeDialog dialog={s.overlay === "event_scope" ? s.eventScopeDialog : null} onOpenChange={close} />
        <ServerSearchDialog dialog={s.overlay === "server_search" ? s.serverSearchDialog : null} onOpenChange={close} />
        <SignaturesDialog dialog={s.overlay === "signatures" ? s.signaturesDialog : null} onOpenChange={close} />
        <BlockSenderDialog dialog={s.overlay === "block_sender" ? s.blockDialog : null} onOpenChange={close} />
        <BlockedSendersDialog open={s.overlay === "blocked_senders"} onOpenChange={close} />
        <NotePromptDialog prompt={s.overlay === "note_prompt" ? s.notePrompt : null} />
        <NotesListDialog open={s.overlay === "notes"} onOpenChange={close} />
        <ActivityLogDialog open={s.overlay === "activity"} onOpenChange={close} />
        <PasswordDialog dialog={s.overlay === "password" ? s.passwordDialog : null} onOpenChange={close} />
        <AccountWizard dialog={s.overlay === "account_wizard" ? s.accountWizard : null} onOpenChange={close} />
        <DeviceCodeDialog open={s.overlay === "device_code"} />
        <ComposeLeaveDialog open={s.overlay === "compose_leave"} />
      </AgentSlotProvider>
    </TerminalSlotProvider>
  );
}
