// The one reducer: GuiEvents, fetched answers and user intents.

import type { Theme } from "@/app/theme";
import type { ReaderMode } from "@/app/readerMode";
import type { TerminalFontSetting } from "@/lib/terminal-font";
import type {
  AccountStateChangedPayload,
  Bootstrap,
  DraftInvalid,
  HoldStatus,
  MutationsRolledBackPayload,
  OperationProgressPayload,
  Progress,
  StateInvalidatePayload,
  SearchOrder,
  StateRemovePayload,
  SyncCompletedPayload,
  ThreadListing,
} from "@/protocol/types";
import type {
  AccountInfo,
  ConnectionStatus,
  FetchOutcome,
  GuiError,
  GuiEvent,
  InterceptedUrl,
  InviteCard,
  LocalSearchHit,
  MailboxListing,
  MessageList,
  MessageMeta,
  MessageSource,
  MovedTo,
  SyncMode,
  VersionInfo,
} from "@/lib/gui-types";
import {
  afterLocalPass,
  finishedSignal,
  hitFetched,
  isOpenable,
  localHit,
  localRerouted,
  openServerSearch,
  orderSearch,
  rerunSearch,
  runForm,
  serverHitSignal,
  serverStarted,
  settledSignal,
  signal,
  startSearch,
  type FormRun,
} from "@/app/search";
import {
  applyMutation,
  dismissHold,
  dropListAnswer,
  holdCancelAnswered,
  holdCancelFailed,
  holdCancelRequested,
  holdEvent,
  isSendOperation,
  isSyncOperation,
  leaves,
  adjustCounts,
  listAnswerIsStale,
  overlayPending,
  rolledBack,
  seedHolds,
  settledEnd,
  settleMutation,
  pushNotice,
  sendRequested,
  sendSignal,
  sendStarted,
  sendStartFailed,
  sendStarting,
  syncRequested,
  syncSignal,
  syncStarted,
  syncTickFailed,
  syncStartFailed,
  type Refusal,
} from "@/app/pending";
import {
  accountExpanded,
  accountNames,
  conversationEntries,
  conversationModeOn,
  draftItems,
  draftsShown,
  emptyLoadable,
  emptyReader,
  expandable,
  filteredDrafts,
  filteredRows,
  isRunning,
  listsConversations,
  memberKey,
  threadKey,
  type ConversationCursor,
  type Expansion,
  isStale,
  LIST_WIDTH_MAX,
  LIST_WIDTH_MIN,
  listKey,
  mailboxSlugs,
  markStale,
  NO_MARKS,
  PALETTE_RECENT_MAX,
  placeDrafts,
  readerKey,
  targetKey,
  type AccountWizard,
  type AppState,
  type BlockDialog,
  type NotePrompt,
  type AgentPanel,
  type ActivityKind,
  type ActivityLevel,
  type AttachmentDialog,
  type CalendarLayout,
  type ComposeDialog,
  type ComposeSession,
  type EventChangeRun,
  type EventDialog,
  type EventRemoveDialog,
  type EventScopeDialog,
  type Layout,
  type Loadable,
  type MessageRef,
  type MutationDialog,
  type MutationKind,
  type Overlay,
  type Pane,
  type RsvpDialog,
  type RsvpResponse,
  type Selection,
  type Target,
  type View,
} from "@/app/state";
import { viewPanes } from "@/app/views";
import { logActivity, logEvent, withNotice } from "@/app/activity";
import { withGivenUp } from "@/app/givenUp";
import { cachedMeta, cacheMeta, clearMetas, dropAccountMetas, dropMeta, touchMeta } from "@/app/readerCache";
import { checkAccount, checkLevel, checkLine, isHealthCheck, keptDismissals, knownCheck, loginMayHaveMoved, withCheck } from "@/app/health";
import {
  closeOutbox,
  isOutboxOperation,
  moveOutboxCursor,
  openOutbox,
  outboxActionFailed,
  outboxActionRequested,
  outboxDiscarded,
  outboxFailed,
  outboxLoaded,
  outboxRetryStarted,
  outboxSignal,
  retryStarting,
  selectOutboxRow,
  staleAllOutboxes,
  staleOutbox,
} from "@/app/outbox";
import type { CalendarInfo, CalendarReminder, MessageListRow, OutboxListing } from "@/protocol/types";
import type { ConversationPatch, ConversationPatchOp, ConversationRow, ListPatch, ListPatchOp } from "@/protocol/generated";
import { applyListPatch, LIST_PATCH_CAPABILITY, PATCH_LOG_CAP, type FlatList } from "@/app/listPatch";
import { applyConversationPatch, CONVERSATION_PATCH_CAPABILITY, resetsConversations, touchedThreads, type ConversationList } from "@/app/conversationPatch";
import { openReminderEvent, reminderDecided, reminderFired, remindersFailed, remindersLoaded, staleReminders } from "@/app/reminders";
import {
  calendarFailed,
  calendarGoTo,
  calendarLoaded,
  calendarsFailed,
  calendarSetLayout,
  calendarShift,
  calendarsLoaded,
  moveCalendarCursor,
  openCalendar,
  refreshCalendar,
  selectCalendarEntry,
  staleCalendar,
  toggleCalendarsPanel,
  type CalendarLoad,
} from "@/app/calendar";
import {
  bootstrapInvites,
  inviteFailed,
  inviteLoaded,
  inviteRefusalLoaded,
  isRsvpOperation,
  openRsvpDialog,
  rsvpRequested,
  rsvpSignal,
  rsvpStarted,
  rsvpStartFailed,
  rsvpStarting,
  staleInvitations,
  wantInvite,
} from "@/app/rsvp";
import {
  inviteSendFailed,
  inviteSending,
  inviteSendRequested,
  inviteSendStarted,
  inviteSignal,
  isInviteOperation,
  openInviteDialog,
} from "@/app/invite";
import {
  eventCreateFailed,
  eventCreateRequested,
  eventCreateSignal,
  eventCreateStarted,
  eventCreating,
  isEventCreateOperation,
  openEventDialog,
} from "@/app/eventForm";
import {
  eventChangeFailed,
  eventChangeRequested,
  eventChangeSignal,
  eventChangeStarted,
  eventChanging,
  isEventChangeOperation,
  openEventRemove,
  openEventScope,
  openEventSeriesForm,
} from "@/app/eventChange";
import {
  contactsFailed,
  contactsLoaded,
  dropContacts,
  followContacts,
  isRebuildOperation,
  moveContactsCursor,
  rebuildRequested,
  rebuildSignal,
  rebuildStarted,
  rebuildStartFailed,
  rebuildStarting,
  reopenContacts,
  selectContact,
  setContactsQuery,
  setContactsSearching,
  staleAllContacts,
  staleContacts,
} from "@/app/contacts";
import type { ConfigSnapshot, ContactSearch, SecretKind, SignatureListing } from "@/lib/gui-types";
import type { AccountCredentials, CheckStatus, ConfigChanged, ConfigInvalid } from "@/protocol/types";
import {
  closePasswordDialog,
  configChanged,
  configFailed,
  configInvalid,
  configLoaded,
  openAccountWizard,
  openPasswordDialog,
  openSettings,
} from "@/app/settings";
import {
  isSignInOperation,
  signInCancelling,
  signInClosed,
  signInRebootstrapped,
  signInRequested,
  signInSignal,
  signInStarted,
  signInStartFailed,
  signInStarting,
} from "@/app/signin";
import { blockedSendersFailed, blockedSendersLoaded, blockedSendersReplaced, openBlockedSenders } from "@/app/senders";
import { agentOpened, agentStatus, bandLoaded, notesFailed, notesLoaded, notesReplaced, openNotesList } from "@/app/notes";
import type { Note } from "@/protocol/types";
import {
  dropSignatures,
  openSignaturesDialog,
  signaturesFailed,
  signaturesLoaded,
  staleAllSignatures,
  wantSignatures,
} from "@/app/signatures";
import {
  updateChecked,
  updateFailureDismissed,
  updateFound,
  updateInstallFailed,
  updateInstalled,
  updateInstallStarted,
  updateLater,
  updateProgressed,
  updateStatusRead,
} from "@/app/updates";
import type { UpdateAvailable, UpdateCheck, UpdateProgress, UpdateStatus } from "@/lib/gui-types";

export type Action =
  | { type: "gui_event"; event: GuiEvent }
  | { type: "connection_status"; status: ConnectionStatus }
  | { type: "version_info"; info: VersionInfo }
  | { type: "theme_set"; theme: Theme }
  | { type: "reader_mode_set"; mode: ReaderMode }
  | { type: "terminal_font_set"; font: TerminalFontSetting }
  | { type: "draft_view_toggled"; key: string }
  | { type: "draft_view_reset" }
  | { type: "accounts_loaded"; gen: number; accounts: AccountInfo[] }
  | { type: "accounts_failed"; gen: number; error: GuiError }
  | { type: "mailboxes_loaded"; account: string; gen: number; listing: MailboxListing }
  | { type: "mailboxes_failed"; account: string; gen: number; error: GuiError }
  /**
   * `lgen` is `listGen[key]` when the list was requested; an answer from
   * before the list's last optimistic change is dropped. Absent, the answer
   * is taken as current.
   */
  | { type: "messages_loaded"; key: string; gen: number; lgen?: number; list: MessageList }
  | { type: "messages_failed"; key: string; gen: number; error: GuiError }
  /** List `account`'s mailboxes one row per conversation, or flat again (ticket 0142). */
  | { type: "conversation_mode"; account: string; on: boolean }
  /** Show the members under the conversation row of `thread_id`; the cursor stays where it is. */
  | { type: "conversation_expand"; thread_id: string }
  /** Hide them; a cursor on one of them goes to the header. */
  | { type: "conversation_collapse"; thread_id: string }
  /** `message_thread` answered for the expansion of `thread_id` in the list `key`. */
  | { type: "thread_loaded"; key: string; thread_id: string; gen: number; thread: ThreadListing }
  | { type: "thread_failed"; key: string; thread_id: string; gen: number; error: GuiError }
  /** A click on a conversation header (`member` null) or on one of its members (`memberKey`). */
  | { type: "select_conversation"; thread_id: string; member: string | null; focus?: Pane }
  /** The headers of `key`, asked at the reader's `gen` and the cache's `cacheGen`. */
  | { type: "reader_loaded"; key: string; gen: number; cacheGen: number; meta: MessageMeta }
  /** The headers of the neighbour the reader read ahead while the app was idle. */
  | { type: "reader_prefetched"; key: string; cacheGen: number; meta: MessageMeta }
  | { type: "reader_failed"; key: string; gen: number; error: GuiError }
  | { type: "select_account"; account: string }
  | { type: "select_mailbox"; account: string; slug: string; focus?: Pane }
  | { type: "select_message"; message: Omit<MessageRef, "verified">; focus?: Pane }
  | { type: "select_draft"; id: string; focus?: Pane }
  /** A server-only search hit, by its key: it has no row to open. */
  | { type: "select_hit"; key: string; focus?: Pane }
  | { type: "move_selection"; to: number | "first" | "last"; relative: boolean }
  | { type: "move_sidebar_cursor"; delta: number }
  | { type: "sidebar_enter" }
  | { type: "jump_mailbox"; index: number }
  | { type: "open_account_picker" }
  | { type: "toggle_account_expanded"; account: string }
  | { type: "expand_account"; account: string }
  | { type: "focus"; pane: Pane }
  | { type: "pane_focused"; pane: Pane }
  | { type: "cycle_focus"; dir: 1 | -1 }
  | { type: "back" }
  | { type: "up" }
  | { type: "clear_selection" }
  | { type: "toggle_zoom" }
  | { type: "toggle_sidebar" }
  | { type: "set_sidebar_open"; open: boolean }
  | { type: "set_list_width"; px: number }
  | { type: "set_layout"; layout: Layout }
  /** Show a view (app/views.ts); focus goes to its pane. */
  | { type: "switch_view"; view: View }
  | { type: "overlay"; overlay: Overlay }
  | { type: "open_dialog"; dialog: MutationDialog }
  | { type: "open_compose"; dialog: ComposeDialog }
  | { type: "open_attachments"; dialog: AttachmentDialog }
  /** A save went to `dir`, which the next Save dialog offers. */
  | { type: "save_dir"; dir: string }
  // `f` on a server-only hit (app/attachments.ts dispatches these around `message_fetch`).
  | { type: "hit_fetch_started"; key: string }
  | { type: "hit_fetched"; key: string; outcome: FetchOutcome }
  | { type: "hit_fetch_failed"; key: string; error: GuiError }
  // The external editor sessions (app/compose.ts dispatches these around `editor_open`).
  | { type: "compose_opening"; account: string; draftId: string; path: string }
  | { type: "compose_editing"; account: string; draftId: string; editor: string }
  | { type: "compose_failed"; account: string; draftId: string; error: GuiError }
  /** Forget a session, of either route; the embedded child is killed by its pane's unmount. */
  | { type: "compose_done"; account: string; draftId: string }
  // The embedded sessions (app/compose.ts and components/compose/TerminalHost.tsx).
  /**
   * Open the draft in the embedded editor, or show its running one; a dead one spawns again.
   * `view` opens a received message's read-only rendition instead, under `viewId(source)`.
   */
  | { type: "compose_embedded"; account: string; draftId: string; path: string; view?: { source: MessageSource } }
  | { type: "compose_started"; account: string; draftId: string; spawn: number; session: number; editor: string }
  | { type: "compose_spawn_failed"; account: string; draftId: string; spawn: number; error: GuiError }
  | { type: "compose_exited"; account: string; draftId: string; spawn: number; code: number | null; signal: number | null }
  /** The banner's Show: bring a background session back to the reader area. */
  | { type: "compose_show"; account: string; draftId: string }
  /** The exit summary's draft is gone (or dismissed): the reader shows the selection again. */
  | { type: "compose_summary_closed" }
  /** The window's close was asked for while an embedded editor runs. */
  | { type: "compose_close_requested" }
  /** "Keep editing in the background": the held navigation runs, the editor keeps running. */
  | { type: "compose_leave_keep" }
  /** "Close the editor": the shown session is forgotten (its child killed), then the held navigation runs. */
  | { type: "compose_leave_close" }
  /** A notice of the activity area from outside a mutation batch. */
  | { type: "activity"; kind: ActivityKind; account: string | null; text: string; rows?: { key: string; label: string; reason: string }[] }
  | { type: "filter"; text: string }
  /**
   * Enter in the list header's field, the TUI's Enter in its `/` field: the
   * filter stays and the list takes the keys, on the selected row when the
   * filter kept it, else on the first row it shows.
   */
  | { type: "filter_commit" }
  /** Escape in the list header's field, the TUI's Escape in its `/` field: the filter clears and the list takes the keys. */
  | { type: "filter_clear" }
  /** The notice line; the activity log keeps every text, at `level` (info when absent). */
  | { type: "notice"; text: string | null; level?: ActivityLevel }
  /** `!`: hide or show the activity area's notices. */
  | { type: "toggle_activity_hidden" }
  /** An action ran from the palette: it leads `prefs.paletteRecent`. */
  | { type: "palette_ran"; id: string }
  | { type: "error"; error: GuiError | null }
  | { type: "search_local"; query: string }
  /** `order` is the one the daemon echoed (PERSO-273). */
  | { type: "search_local_loaded"; seq: number; hits: LocalSearchHit[]; order: SearchOrder }
  | { type: "search_local_failed"; seq: number; error: GuiError }
  /** `search_local` refused a query only the server can answer: run it there. */
  | { type: "search_local_rerouted"; seq: number; mailbox: string | null }
  /** `ff`: the Server Search form. */
  | { type: "open_server_search" }
  /** The Server Search form's Enter, once its query is built. */
  | { type: "search_run"; run: FormRun }
  | { type: "search_server"; query: string }
  | { type: "search_server_started"; seq: number; operation_id: string }
  | { type: "search_server_failed"; seq: number; error: GuiError }
  | { type: "search_server_cancelled"; operation_id: string; outcome: "cancelled" | "already_settled" }
  | { type: "exit_search" }
  /** The order every search asks for, and the shown one run again in it (PERSO-273). */
  | { type: "search_order"; order: SearchOrder }
  | { type: "intercepted_fetched"; urls: InterceptedUrl[] }
  | { type: "dismiss_intercept"; entry: InterceptedUrl }
  /** Hide a health line until its check's detail changes (src/app/health.ts). */
  | { type: "dismiss_check"; name: string; status: CheckStatus; detail: string }
  // Mutations (app/mutations.ts dispatches these around each command).
  | {
      type: "mutation_apply";
      batch: number;
      kind: MutationKind;
      targets: Target[];
      destination?: string | null;
      value?: boolean | null;
    }
  | {
      type: "mutation_settled";
      batch: number;
      kind: MutationKind;
      account: string;
      done: Target[];
      failed: Refusal[];
      value?: boolean | null;
      moved_to?: MovedTo | null;
    }
  | { type: "mutation_failed"; batch: number; kind: MutationKind; account: string; targets: Target[]; error: GuiError }
  | { type: "hold_cancel_requested"; operation_id: string }
  | { type: "hold_cancel_answered"; operation_id: string; cancelled: boolean }
  | { type: "hold_cancel_failed"; operation_id: string; error: GuiError }
  | { type: "dismiss_hold"; operation_id: string }
  | { type: "sync_requested" }
  | { type: "sync_started"; operation_id: string; account: string; mode: SyncMode }
  | { type: "sync_failed"; account: string; error: GuiError }
  // A send this window started (app/mutations.ts dispatches these around `send_draft` and `send_approved`).
  | { type: "send_requested"; token: number; kind: "draft" | "approved"; account: string; drafts: string[]; subject: string | null }
  | { type: "send_started"; token: number; operation_id: string; held: boolean }
  | { type: "send_failed"; token: number; error: GuiError; invalid: DraftInvalid | null }
  | { type: "dismiss_notice"; id: number }
  | { type: "dismiss_all_notices" }
  /** One `operation.progress` of an operation this window awaits (the Rust layer drops the others). */
  | { type: "operation_progress"; operation_id: string; progress: Progress }
  // The outbox (app/outbox.ts; app/mutations.ts dispatches the row actions around their commands).
  | { type: "open_outbox"; account: string }
  | { type: "close_outbox" }
  | { type: "outbox_loaded"; account: string; gen: number; listing: OutboxListing }
  | { type: "outbox_failed"; account: string; gen: number; error: GuiError }
  | { type: "outbox_select"; row_id: number }
  | { type: "outbox_action_requested"; token: number; kind: "retry" | "discard"; account: string; row_id: number }
  | { type: "outbox_retry_started"; token: number; operation_id: string }
  | { type: "outbox_discarded"; token: number; message_id: string }
  | { type: "outbox_action_failed"; token: number; error: GuiError }
  // The Calendar view (app/calendar.ts).
  | { type: "calendar_loaded"; gen: number; load: CalendarLoad }
  | { type: "calendar_failed"; gen: number; error: GuiError }
  | { type: "calendars_loaded"; gen: number; calendars: CalendarInfo[] }
  | { type: "calendars_failed"; gen: number; error: GuiError }
  | { type: "calendar_select"; key: string }
  | { type: "calendar_go_to"; day: string }
  | { type: "calendar_shift"; forward: boolean }
  | { type: "calendar_layout"; layout: CalendarLayout }
  | { type: "calendar_toggle_calendars" }
  | { type: "calendar_refresh" }
  // The calendar reminders (app/reminders.ts).
  | { type: "reminders_loaded"; gen: number; reminders: CalendarReminder[] }
  | { type: "reminders_failed"; gen: number; error: GuiError }
  | { type: "reminder_decided"; account: string; event: string }
  | { type: "reminder_open"; account: string; event: string; start: string }
  | { type: "mail_open"; account: string }
  /** The event card's "Open mail": the invitation mail in the Mail view. */
  | { type: "open_event_mail"; account: string; mailbox: string; row_id: number; selector: string }
  // The invitations (app/rsvp.ts): the reader's cards, the New invitation form's Graph refusal, the answers.
  | { type: "invite_loaded"; key: string; gen: number; card: InviteCard | null }
  | { type: "invite_failed"; key: string; gen: number; error: GuiError }
  | { type: "invite_refusal_loaded"; account: string; refusal: string | null }
  | { type: "open_rsvp"; dialog: RsvpDialog }
  | { type: "rsvp_requested"; token: number; account: string; event: string; response: RsvpResponse; summary: string }
  | { type: "rsvp_started"; token: number; operation_id: string }
  | { type: "rsvp_failed"; token: number; error: GuiError }
  // A new invitation (app/invite.ts).
  | { type: "open_invite"; account: string }
  | { type: "invite_send_requested"; token: number; account: string; subject: string }
  | { type: "invite_send_started"; token: number; operation_id: string }
  | { type: "invite_send_failed"; token: number }
  // A new event (app/eventForm.ts).
  | { type: "open_event_form"; dialog: EventDialog }
  | { type: "event_create_requested"; token: number; account: string; summary: string; dialog: EventDialog }
  | { type: "event_create_started"; token: number; operation_id: string; transaction_id: string }
  | { type: "event_create_failed"; token: number }
  // Changing, cancelling and deleting an event (app/eventChange.ts).
  | { type: "open_event_remove"; dialog: EventRemoveDialog }
  | { type: "open_event_scope"; dialog: EventScopeDialog }
  | { type: "open_event_series_form"; chosen: EventScopeDialog; dialog: EventDialog }
  | { type: "event_change_requested"; token: number; account: string; summary: string; kind: EventChangeRun["kind"]; dialog: EventDialog | null; removal: EventRemoveDialog | null }
  | { type: "event_change_started"; token: number; operation_id: string }
  | { type: "event_change_failed"; token: number }
  // The Contacts view (app/contacts.ts).
  | { type: "contacts_loaded"; account: string; gen: number; search: ContactSearch }
  | { type: "contacts_failed"; account: string; gen: number; error: GuiError }
  | { type: "contacts_select"; address: string }
  | { type: "contacts_query"; query: string }
  | { type: "contacts_searching"; searching: boolean }
  | { type: "rebuild_requested"; token: number; account: string }
  | { type: "rebuild_started"; token: number; operation_id: string }
  | { type: "rebuild_failed"; token: number; error: GuiError }
  // The Signatures dialog (app/signatures.ts).
  | { type: "open_signatures"; account: string }
  | { type: "signatures_loaded"; account: string; gen: number; listing: SignatureListing }
  | { type: "signatures_failed"; account: string; gen: number; error: GuiError }
  /** A change of the dialog's own, answered or refused: every listing is read again. */
  | { type: "signatures_changed" }
  // The blocked senders (app/senders.ts, PERSO-261).
  | { type: "open_block_sender"; dialog: BlockDialog }
  | { type: "open_blocked_senders" }
  | { type: "blocked_senders_loaded"; gen: number; entries: string[] }
  | { type: "blocked_senders_failed"; gen: number; error: GuiError }
  /** The whole list, as a block or an unblock answered it. */
  | { type: "blocked_senders_set"; entries: string[] }
  // The notes on mail (app/notes.ts, PERSO-315).
  | { type: "open_note_prompt"; prompt: NotePrompt }
  /** A preset's letter whose preset needs a text, or Space (`null`): the text step. */
  | { type: "note_prompt_pick"; preset: string | null; send: boolean }
  | { type: "open_notes_list" }
  | { type: "notes_loaded"; gen: number; notes: Note[] }
  | { type: "notes_failed"; gen: number; error: GuiError }
  | { type: "note_band_loaded"; selector: string; gen: number; note: Note | null }
  /** `fN`: the noted mail only, or every row again. */
  | { type: "toggle_noted_only" }
  /** The note's mail in Mail: its mailbox, then the message the list confirms by its selector. */
  | { type: "open_note_mail"; account: string; mailbox: string; selector: string; message_id: string }
  | { type: "open_note_draft"; account: string; id: string }
  /** A hand-off opens the agent in the panel, which starts it. */
  | { type: "agent_open"; text: string; ids: string[]; date: string }
  | { type: "agent_status"; spawn: number; status: AgentPanel["status"] }
  | { type: "agent_toggle" }
  | { type: "agent_close" }
  // The Settings view (app/settings.ts).
  | { type: "config_loaded"; gen: number; snapshot: ConfigSnapshot }
  | { type: "config_failed"; gen: number; error: GuiError }
  /** A reload answered: the notice line says so, and the daemon's own event already logged it. */
  | { type: "config_reloaded"; text: string }
  | { type: "open_password"; account: string; kind: SecretKind | null }
  | { type: "close_password"; account: string; kind: SecretKind | null }
  | { type: "credentials_loaded"; gen: number; credentials: AccountCredentials }
  | { type: "credentials_failed"; gen: number; error: GuiError }
  | { type: "open_account_wizard"; preset?: AccountWizard["preset"] }
  | { type: "sign_in_requested"; token: number; account: string; candidate?: boolean }
  | { type: "sign_in_started"; token: number; operation_id: string }
  | { type: "sign_in_failed"; token: number; error: GuiError }
  | { type: "sign_in_cancelling" }
  | { type: "sign_in_closed" }
  // The app's own update (app/updates.ts).
  /** `update:available`, the silent startup check's find. */
  | { type: "update_available"; update: UpdateAvailable }
  /** `update_check` answered; `manual` says so on the notice line. */
  | { type: "update_checked"; check: UpdateCheck; manual: boolean }
  /** `update_status` answered: Settings' line, and at startup an update this run already holds or installed. */
  | { type: "update_status"; status: UpdateStatus }
  | { type: "update_install_started"; version: string }
  /** One message of `update_install`'s channel. */
  | { type: "update_progress"; progress: UpdateProgress }
  /** `update_install` resolved. */
  | { type: "update_installed" }
  | { type: "update_install_failed"; reason: string }
  /** The card's Later. */
  | { type: "update_later" }
  /** The failure card's Dismiss. */
  | { type: "update_dismiss" }
  /** Restart into the update while an embedded editor runs: the leave question asks first. */
  | { type: "update_restart_asked" }
  // The list's multi-select, by `targetKey`.
  | { type: "mark_toggle"; key: string }
  | { type: "mark_set"; keys: string[]; on: boolean }
  | { type: "mark_range"; key: string }
  | { type: "mark_all" }
  | { type: "mark_clear" };

const HISTORY_CAP = 32;
const INTERCEPT_CAP = 100;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function withFocus(s: AppState, pane: Pane): AppState {
  if (s.focus === pane) return { ...s, focusSeq: s.focusSeq + 1 };
  const history = [...s.history, s.focus].slice(-HISTORY_CAP);
  return { ...s, focus: pane, history, focusSeq: s.focusSeq + 1 };
}

function defaultMailbox(s: AppState, account: string): string | null {
  const listing = s.mailboxes[account]?.data;
  const rows =
    listing?.mailboxes.map((m) => ({ slug: m.slug, role: m.role })) ??
    s.bootstrap?.snapshot.mailboxes[account]?.map((m) => ({ slug: m.slug, role: m.role })) ??
    [];
  return rows.find((r) => r.role === "inbox")?.slug ?? rows[0]?.slug ?? null;
}

function defaultAccount(s: AppState, names: string[]): string | null {
  const flagged = s.accounts.data?.find((a) => a.default && names.includes(a.name));
  return flagged?.name ?? names[0] ?? null;
}

/** Point the message list at a (possibly new) account/mailbox. */
function retarget(s: AppState, sel: Selection, pickTop = false): AppState {
  const key = sel.account && sel.mailbox ? listKey(sel.account, sel.mailbox) : null;
  // The generation carries on past the last list's rather than restarting:
  // a read asked before leaving a mailbox can land after coming back to it,
  // and a restarted count would rank it newer than the reads after it, so
  // `listAnswerIsStale` dropped every fresh read and the list kept the old
  // answer, without the mail a tick brought in (PERSO-80).
  const messages =
    key === s.messages.key ? s.messages : { ...emptyLoadable<MessageList>(), gen: s.messages.gen + 1, key, pickTop };
  const cursor =
    sel.account && sel.mailbox ? { account: sel.account, slug: sel.mailbox } : s.sidebarCursor;
  const same = key === s.messages.key;
  return {
    ...s,
    selection: sel,
    messages,
    sidebarCursor: cursor,
    filter: same ? s.filter : "",
    marked: same ? s.marked : NO_MARKS,
    expanded: same ? s.expanded : {},
  };
}

/**
 * The selection the mailbox list owns: the live one, or while a search shows
 * its hits, the one the search will restore.
 */
function listSelection(s: AppState): Selection {
  return s.search ? s.search.restore.selection : s.selection;
}

function setListSelection(s: AppState, sel: Selection): AppState {
  if (!s.search) return { ...s, selection: sel };
  return { ...s, search: { ...s.search, restore: { ...s.search.restore, selection: sel } } };
}

/** Leave the search: the mailbox list and its selection come back. */
function endSearch(s: AppState): AppState {
  const search = s.search;
  if (!search) return s;
  let next: AppState = { ...s, search: null, filter: "", selection: search.restore.selection, marked: NO_MARKS };
  const list = next.messages.data;
  if (next.selection.message && !next.selection.message.verified && list && !isStale(next.messages)) {
    next = reverify(next, list);
  }
  if (!next.selection.message) next = { ...next, reader: emptyReader() };
  return next;
}

/**
 * The first answer of a mailbox just opened: the cursor goes on its top row
 * unless something is selected already (a selection a re-bootstrap kept, or
 * one the user made meanwhile), or a search shows its hits instead.
 */
function pickTopRow(s: AppState): AppState {
  if (!s.messages.pickTop) return s;
  const next: AppState = { ...s, messages: { ...s.messages, pickTop: false } };
  const sel = next.selection;
  if (next.search || sel.message || sel.draft || sel.hit) return next;
  const top = visibleItems(next)[0];
  return top ? selectItem(next, top) : next;
}

function selectMailbox(s: AppState, account: string, slug: string): AppState {
  s = endSearch(s);
  if (s.selection.account === account && s.selection.mailbox === slug) {
    return { ...s, sidebarCursor: { account, slug } };
  }
  return retarget(s, { account, mailbox: slug, message: null, draft: null, hit: null }, true);
}

export type ListItem =
  | { kind: "message"; ref: Omit<MessageRef, "verified"> }
  | { kind: "draft"; id: string }
  | { kind: "hit"; key: string }
  /** A conversation header (ticket 0142): `ref` is its `latest`, what the reader shows. */
  | { kind: "conversation"; thread_id: string; ref: Omit<MessageRef, "verified">; member_ids: number[] }
  /** An expanded member: a message (`ref`) in any mailbox, or a draft. */
  | { kind: "member"; thread_id: string; key: string; ref: Omit<MessageRef, "verified"> | null; draft: string | null };

/**
 * The rows the list pane shows, after the local filter, or the search's
 * hits; a server-only hit is an item of its own, which has no row.
 */
export function visibleItems(s: AppState): ListItem[] {
  if (s.search) {
    return s.search.hits.map((h): ListItem =>
      isOpenable(h)
        ? { kind: "message", ref: { row_id: h.row_id!, message_id: h.message_id!, selector: h.selector! } }
        : { kind: "hit", key: h.key },
    );
  }
  const list = s.messages.data;
  if (list?.kind === "drafts") {
    return filteredDrafts(list, s.filter, s.notedOnly, s.draftPlaces).map((d) => ({ kind: "draft", id: d.id }));
  }
  if (list?.kind === "conversations") {
    return conversationEntries(list, s.expanded, s.filter, s.notedOnly).map((e): ListItem => {
      if (e.kind === "header") {
        const l = e.row.latest;
        return {
          kind: "conversation",
          thread_id: e.row.thread_id,
          ref: { row_id: l.id, message_id: l.message_id, selector: l.selector },
          member_ids: e.row.member_ids,
        };
      }
      const m = e.member;
      return {
        kind: "member",
        thread_id: e.thread_id,
        key: memberKey(m),
        ref: m.draft_id ? null : { row_id: m.id, message_id: m.message_id, selector: m.selector },
        draft: m.draft_id ?? null,
      };
    });
  }
  return filteredRows(list, s.filter, s.notedOnly).map((r) => ({
    kind: "message",
    ref: { row_id: r.id, message_id: r.message_id, selector: r.selector },
  }));
}

function currentIndex(s: AppState, items: ListItem[]): number {
  const sel = s.selection;
  const c = sel.conversation ?? null;
  return items.findIndex((it) =>
    it.kind === "draft"
      ? sel.draft === it.id
      : it.kind === "hit"
        ? sel.hit === it.key
        : it.kind === "conversation"
          ? c !== null && c.member === null && c.thread_id === it.thread_id
          : it.kind === "member"
            ? c !== null && c.thread_id === it.thread_id && c.member === it.key
            : sel.message !== null && sel.message.message_id === it.ref.message_id &&
              sel.message.selector === it.ref.selector,
  );
}

/** The message the reader reads ahead: the row next to the cursor the way the last move went; null for none. */
export function readAhead(s: AppState): { account: string; rowId: number } | null {
  const account = s.selection.account;
  if (!account || s.view !== "mail" || s.outboxView) return null;
  const items = visibleItems(s);
  const cur = currentIndex(s, items);
  const it = cur < 0 ? undefined : items[cur + s.readerAhead];
  const ref = it && (it.kind === "message" || it.kind === "conversation" || it.kind === "member") ? it.ref : null;
  return ref ? { account, rowId: ref.row_id } : null;
}

/** The `itemKey` of the row under the cursor, what `v` marks; null with no cursor row. */
export function cursorKey(s: AppState): string | null {
  const items = visibleItems(s);
  const cur = currentIndex(s, items);
  return cur >= 0 ? itemKey(shownAccount(s), items[cur]) : null;
}

/** The account the shown list or search belongs to. */
function shownAccount(s: AppState): string {
  return s.search?.account ?? s.selection.account ?? "";
}

/**
 * A list item's `targetKey`; a conversation header's is its thread's
 * (`threadKey`), since it stands for several rows.
 */
function itemKey(account: string, it: ListItem): string {
  if (it.kind === "hit") return `${account}#hit:${it.key}`;
  if (it.kind === "conversation") return threadKey(account, it.thread_id);
  if (it.kind === "member") return it.draft !== null ? targetKey({ account, draft: it.draft }) : targetKey({ account, row_id: it.ref!.row_id });
  return it.kind === "draft" ? targetKey({ account, draft: it.id }) : targetKey({ account, row_id: it.ref.row_id });
}

/**
 * What a mutation names an item by; a server-only hit has nothing to name.
 * A conversation header names its members in the listed mailbox, the
 * `member_ids`, and nothing in another mailbox (ticket 0142).
 */
function itemTargets(account: string, it: ListItem): Target[] {
  if (it.kind === "hit") return [];
  if (it.kind === "conversation") return it.member_ids.map((row_id) => ({ account, row_id }));
  if (it.kind === "member") return it.draft !== null ? [{ account, draft: it.draft }] : [{ account, row_id: it.ref!.row_id }];
  return it.kind === "draft" ? [{ account, draft: it.id }] : [{ account, row_id: it.ref.row_id }];
}

/**
 * What a mutation acts on: the marked rows in list order, or else the
 * selected one. A mark the list no longer shows is not acted on. Marked
 * conversation rows are the union of their members, each row once.
 */
export function actionTargets(s: AppState): Target[] {
  const account = shownAccount(s);
  const seen = new Set<string>();
  return actionItems(s)
    .flatMap((it) => itemTargets(account, it))
    .filter((t) => !seen.has(targetKey(t)) && !!seen.add(targetKey(t)));
}

/**
 * The list items an action acts on: the marked ones in list order, or else
 * the one under the cursor; a mark the list no longer shows is not acted on.
 */
export function actionItems(s: AppState): ListItem[] {
  const account = shownAccount(s);
  const items = visibleItems(s);
  if (s.marked.keys.size > 0) return items.filter((it) => s.marked.keys.has(itemKey(account, it)));
  const cur = currentIndex(s, items);
  return cur >= 0 ? [items[cur]] : [];
}

/**
 * Where the cursor goes when the rows it sits on leave the list: the next
 * row that stays, else the previous one, else nowhere (the TUI's rule).
 */
function cursorAfterLeave(s: AppState, before: ListItem[], gone: ReadonlySet<string>): AppState {
  const account = shownAccount(s);
  const cur = currentIndex(s, before);
  const m = s.selection.message;
  const hidden = cur < 0 && m !== null && gone.has(targetKey({ account, row_id: m.row_id }));
  if (!hidden && (cur < 0 || !gone.has(itemKey(account, before[cur])))) return s;
  const stays = (it: ListItem) => !gone.has(itemKey(account, it));
  const to = cur < 0 ? undefined : (before.slice(cur + 1).find(stays) ?? before.slice(0, cur).reverse().find(stays));
  const next: AppState = to
    ? selectItem(s, to)
    : { ...s, selection: { ...s.selection, message: null, draft: null, hit: null }, reader: emptyReader() };
  return { ...next, focusSeq: next.focusSeq + 1 };
}

/**
 * The rows of a conversation list whose items can carry a mark or the anchor:
 * a marked header's, and an expanded one's, whose members are items too. The
 * items of a row with the filter cleared depend on that row alone, so the
 * items of these rows hold every key of `keys` the whole list's items hold.
 */
function markableRows(s: AppState, list: ConversationList, keys: Iterable<string>): ConversationList {
  const prefix = threadKey(list.account, "");
  const wanted = new Set(Object.keys(s.expanded));
  for (const k of keys) if (k.startsWith(prefix)) wanted.add(k.slice(prefix.length));
  return { ...list, rows: list.rows.filter((r) => wanted.has(r.thread_id)) };
}

/** Drop a list's marks that its reloaded rows no longer have. */
function pruneMarks(s: AppState, list: MessageList): AppState {
  if (s.marked.keys.size === 0 || s.search) return s;
  const present = new Set(
    list.kind === "drafts"
      ? draftItems(list).map((d) => targetKey({ account: list.account, draft: d.id }))
      : list.kind === "conversations"
        ? visibleItems({
            ...s,
            filter: "",
            notedOnly: false,
            messages: { ...s.messages, data: markableRows(s, list, [...s.marked.keys, ...(s.marked.anchor === null ? [] : [s.marked.anchor])]) },
          }).map((it) => itemKey(list.account, it))
        : list.rows.map((r) => targetKey({ account: list.account, row_id: r.id })),
  );
  const keys = new Set([...s.marked.keys].filter((k) => present.has(k)));
  if (keys.size === s.marked.keys.size) return s;
  const anchor = s.marked.anchor !== null && present.has(s.marked.anchor) ? s.marked.anchor : null;
  return { ...s, marked: { keys, anchor } };
}

function marks(s: AppState, a: Extract<Action, { type: `mark_${string}` }>): AppState {
  const account = shownAccount(s);
  const keys = new Set(s.marked.keys);
  switch (a.type) {
    case "mark_toggle":
      if (!keys.delete(a.key)) keys.add(a.key);
      return { ...s, marked: { keys, anchor: a.key } };
    case "mark_set":
      for (const k of a.keys) {
        if (a.on) keys.add(k);
        else keys.delete(k);
      }
      // A conversation row is unmarked with its members: the batch that
      // unmarks them by row is the one that acted on the row (ticket 0142).
      if (!a.on) {
        const off = new Set(a.keys);
        for (const it of visibleItems(s)) {
          if (it.kind === "conversation" && it.member_ids.length > 0 && it.member_ids.every((id) => off.has(targetKey({ account, row_id: id })))) {
            keys.delete(itemKey(account, it));
          }
        }
      }
      return { ...s, marked: { keys, anchor: a.on && a.keys.length > 0 ? a.keys[a.keys.length - 1] : s.marked.anchor } };
    case "mark_range": {
      // From the anchor (else the cursor) to the key, both included, added
      // to what is marked; the anchor stays for the next range.
      const items = visibleItems(s);
      const order = items.map((it) => itemKey(account, it));
      const cur = currentIndex(s, items);
      const anchor = s.marked.anchor ?? (cur >= 0 ? order[cur] : a.key);
      const i = order.indexOf(anchor);
      const j = order.indexOf(a.key);
      if (i < 0 || j < 0) {
        keys.add(a.key);
        return { ...s, marked: { keys, anchor: a.key } };
      }
      for (const k of order.slice(Math.min(i, j), Math.max(i, j) + 1)) keys.add(k);
      return { ...s, marked: { keys, anchor } };
    }
    case "mark_all":
      // A server-only hit cannot be acted on, so it is not marked.
      for (const it of visibleItems(s)) if (it.kind !== "hit") keys.add(itemKey(account, it));
      return { ...s, marked: { keys, anchor: s.marked.anchor } };
    case "mark_clear":
      return s.marked.keys.size === 0 && s.marked.anchor === null ? s : { ...s, marked: NO_MARKS };
  }
}

function selectItem(s: AppState, it: ListItem): AppState {
  if (it.kind === "draft") {
    return { ...s, selection: { ...s.selection, message: null, hit: null, draft: it.id, conversation: null } };
  }
  if (it.kind === "hit") {
    return { ...s, selection: { ...s.selection, message: null, draft: null, hit: it.key, conversation: null }, reader: emptyReader() };
  }
  if (it.kind === "conversation") {
    const conversation: ConversationCursor = { thread_id: it.thread_id, member: null };
    return { ...s, selection: { ...s.selection, draft: null, hit: null, message: { ...it.ref, verified: true }, conversation } };
  }
  if (it.kind === "member") {
    const conversation: ConversationCursor = { thread_id: it.thread_id, member: it.key };
    const message = it.ref ? { ...it.ref, verified: true } : null;
    return { ...s, selection: { ...s.selection, hit: null, draft: it.draft, message, conversation } };
  }
  return { ...s, selection: { ...s.selection, draft: null, hit: null, message: { ...it.ref, verified: true }, conversation: null } };
}

/** The item a conversation cursor names in the shown list, if it shows it. */
function conversationItem(s: AppState, c: ConversationCursor): ListItem | null {
  return (
    visibleItems(s).find((it) =>
      it.kind === "conversation" ? c.member === null && it.thread_id === c.thread_id : it.kind === "member" && it.thread_id === c.thread_id && it.key === c.member,
    ) ?? null
  );
}

/** Expand the conversation row of `threadId`, read through its `latest`. */
function expand(s: AppState, threadId: string): AppState {
  const list = s.messages.data;
  if (list?.kind !== "conversations" || s.expanded[threadId]) return s;
  const row = list.rows.find((r) => r.thread_id === threadId);
  if (!row || !expandable(row)) return s;
  const e: Expansion = { ...emptyLoadable<ThreadListing>(), row_id: row.latest.id };
  return { ...s, expanded: { ...s.expanded, [threadId]: e } };
}

/** Collapse it; a cursor on one of its members goes to its header. */
function collapse(s: AppState, threadId: string): AppState {
  if (!s.expanded[threadId]) return s;
  const expanded = { ...s.expanded };
  delete expanded[threadId];
  let next: AppState = { ...s, expanded };
  const c = s.selection.conversation;
  if (c && c.thread_id === threadId && c.member !== null) {
    const header = conversationItem(next, { thread_id: threadId, member: null });
    if (header) next = { ...selectItem(next, header), focusSeq: next.focusSeq + 1 };
  }
  return next;
}

/**
 * After a conversation list loaded: the expansions of the rows still listed
 * are read again from their (maybe new) `latest`, the others go, and the
 * cursor follows its header by `thread_id`, or a member by its key once the
 * expansion answers. Without a conversation cursor (a list just switched to
 * conversations, a re-bootstrap) the header whose `latest` is the selected
 * message takes the cursor.
 *
 * After a `conversation.patch`, `touched` names the conversations it set or
 * removed: only their expansions are read again, and a conversation cursor
 * on another, whose row did not change, stays as it is.
 */
function reverifyConversations(s: AppState, list: ConversationList, touched?: ReadonlySet<string>): AppState {
  // Built on the first lookup: with no expansion held and the cursor on a
  // conversation a patch did not touch, no row is walked. The last row of a
  // key wins.
  let byThread: Map<string, ConversationRow> | undefined;
  const rowOf = (tid: string) => (byThread ??= new Map(list.rows.map((r) => [r.thread_id, r]))).get(tid);
  const expanded: Record<string, Expansion> = {};
  for (const [tid, e] of Object.entries(s.expanded)) {
    if (touched && !touched.has(tid)) {
      if (rowOf(tid)) expanded[tid] = e;
      continue;
    }
    const row = rowOf(tid);
    if (row) expanded[tid] = { ...markStale(e), row_id: row.latest.id };
  }
  let next: AppState = { ...s, expanded };
  const sel = listSelection(next);
  const c = sel.conversation ?? null;
  const lost = (n: AppState) => {
    const cleared = setListSelection(n, { ...sel, message: null, draft: null, conversation: null });
    return n.search ? cleared : { ...cleared, reader: emptyReader() };
  };
  if (c) {
    if (touched && !touched.has(c.thread_id)) return next;
    const row = rowOf(c.thread_id);
    if (!row) return lost(next);
    if (c.member !== null && expanded[c.thread_id]) return next;
    const l = row.latest;
    const message = { row_id: l.id, message_id: l.message_id, selector: l.selector, verified: true };
    return setListSelection(next, { ...sel, draft: null, message, conversation: { thread_id: c.thread_id, member: null } });
  }
  if (!sel.message || sel.message.verified) return next;
  const want = sel.message;
  const row = list.rows.find((r) => r.latest.message_id === want.message_id) ?? list.rows.find((r) => r.member_ids.includes(want.row_id));
  if (!row) return lost(next);
  const l = row.latest;
  next = setListSelection(next, {
    ...sel,
    message: { row_id: l.id, message_id: l.message_id, selector: l.selector, verified: true },
    conversation: { thread_id: row.thread_id, member: null },
  });
  return next;
}

/**
 * An expansion answered: its members show, and a cursor on one of them is
 * confirmed by its key, else by its `Message-ID` (a row id another daemon
 * instance gave it), else it goes to the header.
 */
function threadLoaded(s: AppState, a: Extract<Action, { type: "thread_loaded" | "thread_failed" }>): AppState {
  const e = s.expanded[a.thread_id];
  if (a.key !== s.messages.key || !e || a.gen < e.loadedGen) return s;
  const settled: Expansion =
    a.type === "thread_loaded" ? { ...e, data: a.thread, loadedGen: a.gen, error: null } : { ...e, loadedGen: a.gen, error: a.error };
  let next: AppState = { ...s, expanded: { ...s.expanded, [a.thread_id]: settled } };
  const sel = listSelection(next);
  const c = sel.conversation;
  if (!c || c.thread_id !== a.thread_id || c.member === null || a.gen !== e.gen) return next;
  const members = settled.data?.messages ?? [];
  const byKey = members.find((m) => memberKey(m) === c.member);
  const byId = byKey ?? (sel.message ? members.find((m) => !m.draft_id && m.message_id === sel.message!.message_id) : undefined);
  if (byId) {
    const message = byId.draft_id ? null : { row_id: byId.id, message_id: byId.message_id, selector: "", verified: true };
    return setListSelection(next, { ...sel, message, draft: byId.draft_id ?? null, conversation: { thread_id: c.thread_id, member: memberKey(byId) } });
  }
  const header = conversationItem({ ...next, filter: "" }, { thread_id: c.thread_id, member: null });
  if (header && !next.search) next = selectItem(next, header);
  return next;
}

/** Flattened sidebar entries, for the cursor. */
/** The sidebar's keyboard stops: the mailboxes it draws, so none of a collapsed account. */
function sidebarEntries(s: AppState): { account: string; slug: string }[] {
  return accountNames(s)
    .filter((account) => accountExpanded(s, account))
    .flatMap((account) => mailboxSlugs(s, account).map((slug) => ({ account, slug })));
}

/**
 * The sidebar follows the selection's account (ticket 0147): a switch opens the
 * account now selected even if it was collapsed by hand, while an account
 * expanded by hand stays so after it is left. A keyboard cursor on an account
 * that is now collapsed falls back to the selection.
 */
function followExpansion(prev: AppState, next: AppState): AppState {
  let s = next;
  const account = s.selection.account;
  if (account && account !== prev.selection.account && s.sidebarExpanded[account] === false) {
    const sidebarExpanded = { ...s.sidebarExpanded };
    delete sidebarExpanded[account];
    s = { ...s, sidebarExpanded };
  }
  const cursor = s.sidebarCursor;
  if (cursor && !accountExpanded(s, cursor.account)) s = { ...s, sidebarCursor: null };
  return s;
}

function parseResource(resource: string): { family: string; parts: string[] } {
  const i = resource.indexOf(":");
  if (i < 0) return { family: resource, parts: [] };
  return { family: resource.slice(0, i), parts: resource.slice(i + 1).split("/") };
}

/**
 * A `state.remove` of `message:<account>/<mailbox>/<uid>` takes the local hit
 * it names out of the search results (PERSO-286): the message left the
 * mailbox the hit lists, moved by another client, a block or the daemon, as
 * this window's own archive of a hit drops it. The mailbox may hold `/`; the
 * uid is the last segment. A server hit carries no uid and stays.
 */
function dropRemovedHit(s: AppState, account: string, mailbox: string, uid: number): AppState {
  if (!s.search || !Number.isInteger(uid)) return s;
  const hits = s.search.hits.filter((h) => !(h.account === account && h.mailbox === mailbox && h.uid === uid));
  return hits.length === s.search.hits.length ? s : { ...s, search: { ...s.search, hits } };
}

function staleMailboxes(s: AppState, account: string): AppState {
  const l = s.mailboxes[account];
  if (!l) return s;
  return { ...s, mailboxes: { ...s.mailboxes, [account]: markStale(l) } };
}

function staleListIf(s: AppState, match: (account: string, mailbox: string) => boolean): AppState {
  const sel = listSelection(s);
  const { account, mailbox } = sel;
  if (!account || !mailbox || !match(account, mailbox)) return s;
  // A listing reload re-verifies the list's selected message by message_id;
  // an open search hit is the search's, not the list's, and stays open.
  const message = sel.message ? { ...sel.message, verified: false } : null;
  return setListSelection({ ...s, messages: { ...markStale(s.messages), key: s.messages.key } }, { ...sel, message });
}

/**
 * Whether a `list.patch` would bring `account`'s `slug` listing as the window
 * holds it: the daemon patches every listing change, and that listing is the
 * held flat list (not a conversation list, whose rows a patch does not
 * describe, nor Drafts, which is `draft.list`'s).
 */
function patchedList(s: AppState, account: string, slug: string): boolean {
  return (
    s.listPatches &&
    s.messages.key === listKey(account, slug) &&
    slug !== "drafts" &&
    !listsConversations(s, account, slug) &&
    (s.messages.data === null || s.messages.data.kind === "messages")
  );
}

/**
 * Whether the held list's patch covers what an invalidate or remove of
 * `account`'s `slug` announces, list and counts both: the list is held with
 * its rows (the counts move by the rows the patch changes), and the scope is
 * the listing's or its counts' (another names a query a patch says nothing of).
 */
function patchCovers(s: AppState, account: string, slug: string, scope?: unknown): boolean {
  if (!patchedList(s, account, slug) || s.messages.data === null) return false;
  if (scope === undefined) return true;
  const query = (scope as { query?: unknown } | null)?.query;
  return query === "list" || query === "counts";
}

/**
 * Whether a `conversation.patch` would bring `account`'s `slug` listing as
 * the window holds it: the daemon patches every change of a conversation
 * listing, and that listing is the shown conversation list.
 */
function patchedConversations(s: AppState, account: string, slug: string): boolean {
  return (
    s.conversationPatches &&
    s.messages.key === listKey(account, slug) &&
    listsConversations(s, account, slug) &&
    (s.messages.data === null || s.messages.data.kind === "conversations")
  );
}

/**
 * Whether the held conversation list's patches cover a change of
 * `account` that an invalidate or remove of `slug` announces: the list is
 * held with its rows, and the scope, when there is one, is the listing's or
 * its counts' (another names a query a patch says nothing of). The counts,
 * which a conversation row cannot tell (it counts `Message-ID`s), are read
 * again as before. Any `slug` of the account will do for a change elsewhere
 * than the shown mailbox (a reply filed in Sent, a draft): by the
 * capability's contract it reaches the list as a patch too.
 */
function conversationsCover(s: AppState, account: string, slug?: string, scope?: unknown): boolean {
  const sel = listSelection(s);
  if (sel.account !== account || !sel.mailbox || !patchedConversations(s, account, sel.mailbox) || s.messages.data === null) return false;
  if (slug !== sel.mailbox || scope === undefined) return true;
  const query = (scope as { query?: unknown } | null)?.query;
  return query === "list" || query === "counts";
}

/**
 * A covered change, whose patch moves `account`'s counts: a counts read
 * already out may predate it, so that read is sent again rather than let
 * settle the sidebar on figures the patch then moves a second time.
 */
function countsCovered(s: AppState, account: string): AppState {
  const l = s.mailboxes[account];
  return l && isStale(l) ? staleMailboxes(s, account) : s;
}

/** Whether a row of `account`'s `mailbox` is pending to leave it (an archive, a move, a delete). */
function leavesPending(s: AppState, account: string, mailbox: string): boolean {
  return Object.values(s.pending).some((e) => e.leave !== null && e.target.account === account && e.source === mailbox && "row_id" in e.target);
}

/** The count of unread rows of a flat list. */
function unreadOf(list: FlatList): number {
  let n = 0;
  for (const r of list.rows) if (!r.flags.seen) n += 1;
  return n;
}

/**
 * A `list.patch`: laid over the held flat list in place of reading it again,
 * the sidebar counts moved by what it changed. A reset (or an op this build
 * does not know) reads the list and the counts again; a patch of a list not
 * held changes nothing. While a read of the list is out the patch is also
 * logged, and laid again over that read's answer (`messages_loaded`).
 */
function listPatched(s: AppState, payload: unknown): AppState {
  const patch = listPatchOf(payload);
  if (!patch || !patchedList(s, patch.account, patch.mailbox)) return s;
  const key = listKey(patch.account, patch.mailbox);
  const held = s.messages.data as FlatList | null;
  if (held !== null && held.account === patch.account && held.mailbox === patch.mailbox) {
    const r = applyListPatch(held, patch);
    if (r === "reset") {
      const next = staleListIf(staleMailboxes(s, patch.account), (a, m) => a === patch.account && m === patch.mailbox);
      return { ...next, listPatchLog: null };
    }
    s = countsCovered(logPatch(s, key, patch), patch.account);
    let list = overlayPending(s, r.list) as FlatList;
    // A pending leave took its row out of the held list and its total, while
    // the daemon may count it still: until it settles, the total moves by the
    // rows the patch showed or took, not to the daemon's figure.
    if (leavesPending(s, patch.account, patch.mailbox)) list = { ...list, total: Math.max(0, held.total + list.rows.length - held.rows.length) };
    const unread = list === r.list ? r.unread : unreadOf(list) - unreadOf(held);
    s = adjustCounts(s, [{ account: patch.account, mailbox: patch.mailbox, total: list.total - held.total, unread }]);
    let next: AppState = { ...s, messages: { ...s.messages, data: list } };
    // The selected row gone from the list: what a reload's re-verification does.
    const sel = listSelection(next);
    if (sel.account === patch.account && sel.mailbox === patch.mailbox && sel.message && !list.rows.some((row) => row.id === sel.message!.row_id)) {
      next = reverify(setListSelection(next, { ...sel, message: { ...sel.message, verified: false } }), list);
    }
    return pruneMarks(next, list);
  }
  // Nothing held yet: the read under way brings the rows, the log what it may
  // predate. A reset may postdate that read, whose answer is then not settled on.
  if (patch.ops.some((op) => op.op === "reset" || op.op === "unknown")) {
    const next = staleListIf(staleMailboxes(s, patch.account), (a, m) => a === patch.account && m === patch.mailbox);
    return { ...next, listPatchLog: null };
  }
  return logPatch(s, key, patch);
}

/**
 * A `conversation.patch`: laid over the held conversation list in place of
 * reading it again, the folds `listPatched` runs for a flat list: the pending
 * changes over it, the selection and marks checked against it. Only the
 * expansions of the conversations it touched are read again. A reset (an op
 * this build does not know, a row without its `ord`) reads the list again; a
 * patch of a list not held changes nothing. While a read of the list is out
 * the patch is also logged, and laid again over that read's answer.
 */
function conversationPatched(s: AppState, payload: unknown): AppState {
  const patch = conversationPatchOf(payload);
  if (!patch || !patchedConversations(s, patch.account, patch.mailbox)) return s;
  const key = listKey(patch.account, patch.mailbox);
  const data = s.messages.data as ConversationList | null;
  const held = data !== null && data.account === patch.account && data.mailbox === patch.mailbox ? data : null;
  const r = held === null ? null : applyConversationPatch(held, patch);
  // A reset while the first read is out too: that read may predate it.
  if (r === "reset" || (held === null && resetsConversations(patch))) {
    return { ...staleListIf(s, (a, m) => a === patch.account && m === patch.mailbox), listPatchLog: null };
  }
  s = logPatch(s, key, patch);
  // Nothing held yet: the read under way brings the rows, the log what it may predate.
  if (r === null) return s;
  const list = overlayPending(s, r) as ConversationList;
  const next = reverifyConversations({ ...s, messages: { ...s.messages, data: list } }, list, touchedThreads(patch));
  return pruneMarks(next, list);
}

/**
 * Log a patch of the list at `key` while a read of it is out, tagged with the
 * list's generation; past `PATCH_LOG_CAP` the log goes and the list is read
 * again, which an answer at the new generation needs none of it for.
 */
function logPatch(s: AppState, key: string, patch: ListPatch | ConversationPatch): AppState {
  if (!isStale(s.messages)) return s.listPatchLog === null ? s : { ...s, listPatchLog: null };
  const kept = s.listPatchLog?.key === key ? s.listPatchLog.entries : [];
  if (kept.length >= PATCH_LOG_CAP) return { ...s, listPatchLog: null, messages: { ...markStale(s.messages), key: s.messages.key } };
  return { ...s, listPatchLog: { key, entries: [...kept, { tag: s.messages.gen, patch }] } };
}

/**
 * A list answer read at generation `gen` with the logged patches that may
 * postdate the read laid over it again: those that arrived at `gen` or later.
 * The ops are idempotent (an insert of a held row is an update, a remove or
 * update of a row not held nothing), so one the read already saw changes
 * nothing. The entries an answer at a later generation needs are kept.
 */
function replayPatches(s: AppState, key: string, gen: number, list: MessageList): { s: AppState; list: MessageList } {
  const log = s.listPatchLog;
  if (!log || log.key !== key) return { s: log ? { ...s, listPatchLog: null } : s, list };
  let out = list;
  for (const e of log.entries) {
    if (e.tag < gen) continue;
    if (out.kind === "messages" && "total" in e.patch) {
      const r = applyListPatch(out, e.patch);
      if (r === "reset") break;
      out = r.list;
    } else if (out.kind === "conversations" && !("total" in e.patch)) {
      const r = applyConversationPatch(out, e.patch);
      if (r === "reset") break;
      out = r;
    }
  }
  const entries = log.entries.filter((e) => e.tag > gen);
  return { s: { ...s, listPatchLog: entries.length > 0 ? { key, entries } : null }, list: out };
}

/**
 * In conversation mode a change anywhere in the account can change a listed
 * conversation (ticket 0142): a reply filed in Sent, a draft that answers one, a
 * message archived from it. So the shown conversation list of `account` is
 * read again on any of them; the loader keeps one read in flight and one
 * owed, so a sync burst costs two reads. A daemon that patches every change
 * of a conversation listing sends those changes as patches instead.
 */
function staleConversations(s: AppState, account: string): AppState {
  const sel = listSelection(s);
  if (sel.account !== account || !listsConversations(s, sel.account, sel.mailbox) || conversationsCover(s, account)) return s;
  return staleListIf(s, (a) => a === account);
}

function patchAccount(s: AppState, name: string, patch: Partial<AccountInfo>): AppState {
  if (!s.accounts.data) return s;
  return {
    ...s,
    accounts: {
      ...s.accounts,
      data: s.accounts.data.map((a) => (a.name === name ? { ...a, ...patch } : a)),
    },
  };
}

function removeAccount(s: AppState, name: string): AppState {
  if (s.search?.account === name) s = endSearch(s);
  if (s.outboxView?.account === name) s = closeOutbox(s);
  s = dropSignatures(dropContacts(staleCalendar(s), name), name);
  const mailboxes = { ...s.mailboxes };
  delete mailboxes[name];
  let next: AppState = {
    ...s,
    mailboxes,
    accounts: s.accounts.data
      ? { ...s.accounts, data: s.accounts.data.filter((a) => a.name !== name) }
      : s.accounts,
    bootstrap: s.bootstrap
      ? {
          ...s.bootstrap,
          snapshot: {
            ...s.bootstrap.snapshot,
            accounts: s.bootstrap.snapshot.accounts.filter((a) => a.name !== name),
          },
        }
      : null,
  };
  if (next.selection.account === name) {
    const account = defaultAccount(next, accountNames(next));
    const mailbox = account ? defaultMailbox(next, account) : null;
    next = retarget(next, { account, mailbox, message: null, draft: null, hit: null });
  }
  return next;
}

/** The file name of a path, what the editing banner calls a draft. */
export function fileName(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

function composeOpening(s: AppState, account: string, draftId: string, path: string): AppState {
  const key = targetKey({ account, draft: draftId });
  // A running embedded editor is never replaced, which would unmount its
  // pane and kill it with its unsaved buffer: it is shown instead.
  if (isRunning(s.compose[key])) return composeEmbedded(toMail(s), account, draftId, path);
  const session: ComposeSession = {
    kind: "external",
    account,
    draftId,
    path,
    name: fileName(path),
    editor: s.compose[key]?.editor ?? null,
    status: "opening",
    message: null,
  };
  // An embedded editor of the same draft stays the reader's only while it is the session.
  const composeShown = s.composeShown === key ? null : s.composeShown;
  return { ...s, compose: { ...s.compose, [key]: session }, composeShown };
}

/** Change an external session's status; an embedded one or none is left alone. */
function composeExternal(s: AppState, account: string, draftId: string, status: "editing" | "error", patch: { editor?: string; message: string | null }): AppState {
  const key = targetKey({ account, draft: draftId });
  const prev = s.compose[key];
  if (prev?.kind !== "external") return s;
  return { ...s, compose: { ...s.compose, [key]: { ...prev, ...patch, status } } };
}

/** Forget a session; the reader shows the selection again if it showed this one. */
function composeForget(s: AppState, key: string): AppState {
  if (!(key in s.compose) && s.composeShown !== key) return s;
  const compose = { ...s.compose };
  delete compose[key];
  return { ...s, compose, composeShown: s.composeShown === key ? null : s.composeShown };
}

/** The embedded session of `key` at spawn `spawn`, which a late frame of an older pane does not match. */
function embeddedAt(s: AppState, key: string, spawn: number) {
  const c = s.compose[key];
  return c?.kind === "embedded" && c.spawn === spawn ? c : null;
}

/**
 * Open a draft in the embedded editor: its running session comes to the
 * reader area, anything else (none, a dead one, an external one) becomes a
 * fresh session whose pane spawns on mount. Another session the reader
 * showed keeps running in the background.
 */
function composeEmbedded(s: AppState, account: string, draftId: string, path: string, view?: { source: MessageSource }): AppState {
  const key = targetKey({ account, draft: draftId });
  const prev = s.compose[key];
  if (isRunning(prev)) return withFocus({ ...s, composeShown: key }, "reader");
  const session: ComposeSession = {
    kind: "embedded",
    account,
    draftId,
    path,
    name: fileName(path),
    editor: prev?.editor ?? null,
    message: null,
    ...(view ? { view } : {}),
    session: null,
    status: { kind: "running" },
    spawn: (prev?.kind === "embedded" ? prev.spawn : 0) + 1,
  };
  return withFocus({ ...s, compose: { ...s.compose, [key]: session }, composeShown: key }, "reader");
}

/**
 * The row of the shown Drafts list that names the file an embedded editor
 * saved, once the draft's id no longer resolves (PERSO-382): a save that
 * broke the frontmatter drops the `id:` the listing knew the draft by, and
 * the watcher announces the file under its stem, as an invalid row. Null
 * while the id still resolves, when no row has the file's path (a file stem
 * can be another draft's id), or when the selection is another draft.
 */
function renamedDraft(s: AppState, c: { account: string; draftId: string; path: string }): string | null {
  const list = s.messages.data;
  if (!draftsShown(s) || list?.account !== c.account || s.selection.account !== c.account) return null;
  const rows = draftItems(list);
  if (rows.some((d) => d.id === c.draftId)) return null;
  const row = rows.find((d) => d.path === c.path);
  const sel = s.selection.draft;
  if (!row || (sel !== null && sel !== c.draftId && sel !== row.id)) return null;
  return row.id;
}

/**
 * The exit frame of an embedded session. Code 0 ends it: the reader shows
 * the draft's summary, or the selection when that is the draft already; a
 * received message's rendition has nothing to summarise, so the reader shows
 * the selection again. Either way the focus the reader held while it showed
 * the editor goes back to the list (PERSO-124). Anything else keeps the
 * session, and its pane's last output, with the status the banner shows.
 */
function composeExited(s: AppState, a: Extract<Action, { type: "compose_exited" }>): AppState {
  const key = targetKey({ account: a.account, draft: a.draftId });
  const c = embeddedAt(s, key, a.spawn);
  if (!c || c.status.kind !== "running") return s;
  if (a.code === 0 && a.signal === null) {
    const toList = (next: AppState) => (s.composeShown === key && s.focus === "reader" ? withFocus(next, "list") : next);
    if (c.view) return toList(composeForget(s, key));
    const compose = { ...s.compose };
    delete compose[key];
    // A save that broke the frontmatter renamed the draft: its row is the file's now (PERSO-382).
    const renamed = renamedDraft(s, c);
    let next = renamed ? setListSelection(s, { ...listSelection(s), draft: renamed }) : s;
    const inDrafts = draftsShown(next) && next.selection.account === a.account;
    const selected = inDrafts && next.selection.draft === (renamed ?? a.draftId);
    if (selected && !renamed) {
      // The editor can exit before the watcher reports the save, while the
      // list still names the draft by an id the daemon may have dropped:
      // Drafts is read again, and its row is found by path before the reader
      // previews it (PERSO-382).
      const path = draftItems(next.messages.data).find((d) => d.id === a.draftId)?.path ?? c.path;
      next = staleListIf(next, (acct, m) => acct === a.account && m === "drafts");
      next = { ...next, draftFollow: { account: a.account, path, gen: next.messages.gen } };
    }
    // The file is gone and nothing else is selected: no summary to show.
    const gone = inDrafts && next.selection.draft === null && !draftItems(next.messages.data).some((d) => d.id === a.draftId || d.path === c.path);
    const composeShown = s.composeShown === key && (selected || gone) ? null : s.composeShown;
    return toList({ ...next, compose, composeShown });
  }
  const status: ComposeSession["status"] =
    a.code !== null && a.signal === null ? { kind: "exited", code: a.code } : { kind: "crashed", code: a.code, signal: a.signal };
  return { ...s, compose: { ...s.compose, [key]: { ...c, status } } };
}

/**
 * What the reader area shows, as far as a navigation can change it: the
 * view, the outbox, the search and the selection.
 */
function readerSubject(s: AppState): string {
  const sel = s.selection;
  const search = s.search ? `${s.search.mode}:${s.search.seq}` : "";
  return [s.view, s.outboxView?.account ?? "", search, sel.account, sel.mailbox, sel.message?.row_id, sel.draft, sel.hit].join("|");
}

/** The intents that navigate: away from a running editor they ask first. */
const LEAVES_EDITOR: ReadonlySet<Action["type"]> = new Set<Action["type"]>([
  "select_account",
  "select_mailbox",
  "select_message",
  "select_conversation",
  "conversation_collapse",
  "select_draft",
  "select_hit",
  "move_selection",
  "filter_commit",
  "sidebar_enter",
  "jump_mailbox",
  "clear_selection",
  "search_local",
  "search_server",
  "search_run",
  "exit_search",
  "switch_view",
  "open_event_mail",
  "mail_open",
  "open_outbox",
  "close_outbox",
  "compose_show",
]);

/**
 * After a navigation: the reader area shows the running editor of the draft
 * now selected, or the selection. A navigation away from a running editor
 * the reader shows is held instead, and the `compose_leave` overlay asks
 * what to do with the editor.
 */
function composeFollow(prev: AppState, next: AppState, a: Action): AppState {
  let target: string | null = null;
  if (a.type === "compose_show") {
    const key = targetKey({ account: a.account, draft: a.draftId });
    if (!isRunning(next.compose[key])) return next;
    target = key;
  } else {
    if (readerSubject(prev) === readerSubject(next)) return next;
    const sel = next.selection;
    if (next.view === "mail" && !next.search && !next.outboxView && sel.account && sel.draft) {
      const key = targetKey({ account: sel.account, draft: sel.draft });
      if (isRunning(next.compose[key])) target = key;
    }
  }
  const shown = prev.composeShown;
  if (target === shown) return next;
  if (shown && isRunning(prev.compose[shown])) {
    return { ...closeDialogs(prev), overlay: "compose_leave", composeLeave: { kind: "navigate", action: a } };
  }
  return { ...next, composeShown: target };
}

/** Every dialog's own state, as an overlay that replaces theirs leaves it. */
function closeDialogs(s: AppState): AppState {
  return {
    ...s,
    dialog: null,
    composeDialog: null,
    attachDialog: null,
    rsvpDialog: null,
    inviteDialog: null,
    eventDialog: null,
    eventRemoveDialog: null,
    eventScopeDialog: null,
    signaturesDialog: null,
  };
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/**
 * A fresh bootstrap replaces the model: selection survives by stable
 * identifier (account name, mailbox slug, message_id), and a reference to a
 * resource the snapshot no longer has is cleared.
 */
function bootstrapModel(s: AppState, bootstrap: Bootstrap): AppState {
  const names = bootstrap.snapshot.accounts.map((a) => a.name);
  const mailboxes: AppState["mailboxes"] = {};
  for (const name of names) {
    const prev = s.mailboxes[name];
    if (prev) mailboxes[name] = markStale(prev);
  }
  let next: AppState = {
    ...s,
    bootstrap,
    // Granted or not at each handshake: a daemon without it reads lists again as before.
    listPatches: (bootstrap.capabilities ?? []).includes(LIST_PATCH_CAPABILITY),
    conversationPatches: (bootstrap.capabilities ?? []).includes(CONVERSATION_PATCH_CAPABILITY),
    resync: null,
    disconnected: null,
    shuttingDown: false,
    // The snapshot's checks are the daemon's current complaints: a window
    // that opens finds them without waiting for a flip that may never come.
    health: bootstrap.snapshot.diagnostics,
    healthDismissed: keptDismissals(s.healthDismissed, bootstrap.snapshot.diagnostics),
    // A rejected login (PERSO-296) may have come with an account check this
    // window did not hold, or gone while away: a restarted daemon has
    // forgotten it.
    credentials: loginMayHaveMoved(s, bootstrap.snapshot.diagnostics) ? markStale(s.credentials) : s.credentials,
    mailboxes,
    accounts: s.accounts.data
      ? markStale({ ...s.accounts, data: s.accounts.data.filter((a) => names.includes(a.name)) })
      : markStale(s.accounts),
  };
  // Each logs once, as the TUI lands the array: a re-bootstrap that finds a
  // check as this window already holds it adds no line.
  for (const check of bootstrap.snapshot.diagnostics) {
    if (!knownCheck(s.health, check)) next = logActivity(next, checkLevel(check.status), checkLine(check));
  }

  const prev = s.selection;
  const kept = prev.account !== null && names.includes(prev.account);
  const account = kept ? prev.account : defaultAccount(next, names);
  next = { ...next, selectionAuto: kept ? s.selectionAuto : account !== null };
  const slugs = account ? (bootstrap.snapshot.mailboxes[account] ?? []).map((m) => m.slug) : [];
  const keepMailbox = account === prev.account && prev.mailbox !== null && slugs.includes(prev.mailbox);
  const mailbox = keepMailbox ? prev.mailbox : account ? defaultMailbox(next, account) : null;
  const same = keepMailbox && account === prev.account;
  const message = same && prev.message ? { ...prev.message, verified: false } : null;
  const draft = same ? prev.draft : null;
  // A conversation cursor is a `thread_id`, which outlives the instance.
  const conversation = same ? (prev.conversation ?? null) : null;

  next = retarget(next, { account, mailbox, message, draft, hit: null, conversation });
  if (same) next = { ...next, messages: { ...markStale(next.messages), key: next.messages.key } };
  // The reader refetches once the list re-verifies the row, and keeps no
  // headers read before: row ids are the daemon instance's.
  next = { ...next, reader: { ...next.reader, load: markStale(next.reader.load) }, readerCache: clearMetas(next.readerCache) };
  if (!message) next = { ...next, reader: emptyReader() };
  const cursor = next.sidebarCursor;
  if (cursor && !(names.includes(cursor.account) && (bootstrap.snapshot.mailboxes[cursor.account] ?? []).some((m) => m.slug === cursor.slug))) {
    next = { ...next, sidebarCursor: account && mailbox ? { account, slug: mailbox } : null };
  }
  return next;
}

/** Keep in the prefs whether the bootstrap served an account, for the next start's shell (`Prefs.hadAccounts`). */
function rememberAccounts(s: AppState, bootstrap: Bootstrap): AppState {
  const hadAccounts = bootstrap.snapshot.accounts.length > 0;
  return s.prefs.hadAccounts === hadAccounts ? s : { ...s, prefs: { ...s.prefs, hadAccounts } };
}

/** Mark the first screen after the bootstrap decided (`AppState.screenSettled`), once and for the session. */
function settleScreen(s: AppState, settled: boolean): AppState {
  return s.screenSettled || !settled ? s : { ...s, screenSettled: true };
}

/**
 * A fresh bootstrap replaces the model: selection survives by stable
 * identifier (account name, mailbox slug, message_id), and a reference to a
 * resource the snapshot no longer has is cleared. A search survives with its
 * hits: the list selection it restores goes through the same rules, a local
 * search runs again (row ids are per daemon instance), and a server search
 * waits for the `operation_settled` or `operation_dropped` the Rust layer's
 * re-query sends.
 */
export function applyBootstrap(s: AppState, bootstrap: Bootstrap): AppState {
  const search = s.search;
  if (!search) return bootstrapModel(s, bootstrap);
  const names = bootstrap.snapshot.accounts.map((a) => a.name);
  const base = bootstrapModel({ ...s, search: null, selection: search.restore.selection }, bootstrap);
  if (!names.includes(search.account)) return base;
  const sameInstance = s.bootstrap?.instance_id === bootstrap.instance_id;
  const hit = sameInstance ? s.selection.message : null;
  const serverHit = sameInstance ? s.selection.hit : null;
  const rerun = search.mode === "local" && !sameInstance;
  // The re-run draws its number from the counter, as `startSearch` does, so
  // the next search cannot land on a number the effect has already started.
  const seq = s.searchSeq + 1;
  return {
    ...base,
    ...(rerun ? { searchSeq: seq } : {}),
    search: {
      ...search,
      restore: { ...search.restore, selection: base.selection },
      ...(rerun ? { status: "searching" as const, seq, error: null } : {}),
    },
    selection: { ...base.selection, message: hit, draft: null, hit: serverHit },
    reader: hit ? { ...s.reader, load: markStale(s.reader.load) } : emptyReader(),
  };
}

/** An `operation.progress` payload as the typed action, or null when it is not one. */
export function progressAction(payload: unknown): Extract<Action, { type: "operation_progress" }> | null {
  const p = payload as Partial<OperationProgressPayload> | null;
  if (!p || typeof p.operation_id !== "string" || typeof p.phase !== "string" || typeof p.done !== "number") return null;
  const total = typeof p.total === "number" ? p.total : null;
  const message = typeof p.message === "string" ? p.message : null;
  return { type: "operation_progress", operation_id: p.operation_id, progress: { phase: p.phase, done: p.done, total, message } };
}

/** An `ord`, the pair of integers a row sorts by, or false. */
function isOrd(ord: unknown): ord is [number, number] {
  return Array.isArray(ord) && ord.length === 2 && ord.every((n) => Number.isInteger(n));
}

/** One `list.patch` op as the typed one, or `unknown` for an op of a kind this build does not know or whose fields are not its kind's. */
function listPatchOp(raw: unknown): ListPatchOp {
  const op = raw as { op?: unknown; row?: { id?: unknown; ord?: unknown } | null; id?: unknown; ord?: unknown } | null;
  switch (op?.op) {
    case "insert":
    case "update":
      return op.row && Number.isInteger(op.row.id) && isOrd(op.row.ord) ? (op as ListPatchOp) : { op: "unknown" };
    case "remove":
      return Number.isInteger(op.id) && isOrd(op.ord) ? { op: "remove", id: op.id as number, ord: op.ord as [number, number] } : { op: "unknown" };
    case "reset":
      return { op: "reset" };
    default:
      return { op: "unknown" };
  }
}

/**
 * A `list.patch` payload as the typed patch, or null when it is not one (no `total` among them). An op this build does not know
 * decodes as `unknown`, which a client applies as a `reset`: a later daemon's new op never makes it refuse the whole patch.
 */
export function listPatchOf(payload: unknown): ListPatch | null {
  const p = payload as { account?: unknown; mailbox?: unknown; total?: unknown; ops?: unknown } | null;
  if (!p || typeof p.account !== "string" || typeof p.mailbox !== "string" || !Number.isInteger(p.total) || !Array.isArray(p.ops)) return null;
  return { account: p.account, mailbox: p.mailbox, total: p.total as number, ops: p.ops.map(listPatchOp) };
}

/** One `conversation.patch` op as the typed one, or `unknown` for an op of a kind this build does not know or whose fields are not its kind's. */
function conversationPatchOp(raw: unknown): ConversationPatchOp {
  const op = raw as { op?: unknown; thread_id?: unknown; rows?: unknown } | null;
  switch (op?.op) {
    case "set":
      return typeof op.thread_id === "string" && Array.isArray(op.rows)
        ? { op: "set", thread_id: op.thread_id, rows: op.rows as ConversationRow[] }
        : { op: "unknown" };
    case "remove":
      return typeof op.thread_id === "string" ? { op: "remove", thread_id: op.thread_id } : { op: "unknown" };
    case "reset":
      return { op: "reset" };
    default:
      return { op: "unknown" };
  }
}

/**
 * A `conversation.patch` payload as the typed patch, or null when it is not
 * one. An op this build does not know decodes as `unknown`, applied as a
 * `reset`, as `listPatchOf` does.
 */
export function conversationPatchOf(payload: unknown): ConversationPatch | null {
  const p = payload as { account?: unknown; mailbox?: unknown; ops?: unknown } | null;
  if (!p || typeof p.account !== "string" || typeof p.mailbox !== "string" || !Array.isArray(p.ops)) return null;
  return { account: p.account, mailbox: p.mailbox, ops: p.ops.map(conversationPatchOp) };
}

/** The operation ended: its last report goes. */
function endProgress(s: AppState, operationId: string): AppState {
  if (!(operationId in s.progress)) return s;
  const progress = { ...s.progress };
  delete progress[operationId];
  return { ...s, progress };
}

/** The reader's cached headers that `kind` may have changed go (src/app/readerCache.ts). */
function readerCacheEvent(s: AppState, kind: string, payload: unknown): AppState {
  const c = s.readerCache;
  let next = c;
  switch (kind) {
    case "state.invalidate":
    case "state.remove": {
      const { family, parts } = parseResource((payload as StateInvalidatePayload | StateRemovePayload).resource);
      if (family === "mailbox" || family === "message" || family === "account") next = dropAccountMetas(c, parts[0] ?? "");
      break;
    }
    case "sync.completed":
    case "mutations.rolled_back": {
      const account = (payload as { account?: unknown }).account;
      next = typeof account === "string" ? dropAccountMetas(c, account) : clearMetas(c);
      break;
    }
    case "message.body_fetched": {
      const { account, row_id } = payload as { account?: unknown; row_id?: unknown };
      if (typeof account === "string" && typeof row_id === "number") next = dropMeta(c, readerKey(account, row_id));
      break;
    }
    case "config.changed":
      next = clearMetas(c);
      break;
  }
  return next === c ? s : { ...s, readerCache: next };
}

function applyEnvelope(s: AppState, kind: string, payload: unknown): AppState {
  // `sync.completed`, `config.changed`, `config.invalid` and
  // `diagnostic.check_changed` get a line in the activity log.
  s = readerCacheEvent(logEvent(s, kind, payload), kind, payload);
  switch (kind) {
    case "state.invalidate": {
      const { resource } = payload as StateInvalidatePayload;
      const { family, parts } = parseResource(resource);
      const account = parts[0] ?? "";
      // No resource names the agenda: it is a fold over the account's mail.
      if (family === "mailbox" || family === "message") s = staleInvitations(s, account);
      if (family === "mailbox" || family === "message" || family === "draft") s = staleConversations(s, account);
      if (family === "mailbox") {
        // A slug may nest (`work/Projects/2026`): the resource's whole rest.
        const slug = parts.slice(1).join("/");
        const scope = (payload as StateInvalidatePayload).scope;
        // The held list's own patch brings its rows and moves its counts;
        // a conversation list's brings its rows, the counts are read again.
        if (patchCovers(s, account, slug, scope)) return countsCovered(s, account);
        if (conversationsCover(s, account, slug, scope)) return staleMailboxes(s, account);
        return staleListIf(staleMailboxes(s, account), (a, m) => a === account && m === slug);
      }
      if (family === "outbox") return { ...staleOutbox(s, account), accounts: markStale(s.accounts) };
      if (family === "draft") {
        return staleListIf(staleMailboxes(s, account), (a, m) => a === account && m === "drafts");
      }
      if (family === "message") {
        // `<account>/<slug>/<id>`, the slug possibly nested.
        const slug = parts.slice(1, -1).join("/");
        const scope = (payload as StateInvalidatePayload).scope;
        if (patchCovers(s, account, slug, scope)) return countsCovered(s, account);
        if (conversationsCover(s, account, slug, scope)) return staleMailboxes(s, account);
        return staleListIf(staleMailboxes(s, account), (a, m) => a === account && m === slug);
      }
      return s;
    }
    case "list.patch":
      return listPatched(s, payload);
    case "conversation.patch":
      return conversationPatched(s, payload);
    case "state.remove": {
      const { resource } = payload as StateRemovePayload;
      const { family, parts } = parseResource(resource);
      const account = parts[0] ?? "";
      if (family === "mailbox" || family === "message") s = staleInvitations(s, account);
      if (family === "message" || family === "draft") s = staleConversations(s, account);
      if (family === "account") return removeAccount(s, account);
      if (family === "mailbox") {
        const slug = parts.slice(1).join("/");
        const sel = listSelection(s);
        let next = staleMailboxes(sel.account === account && sel.mailbox === slug ? endSearch(s) : s, account);
        if (next.selection.account === account && next.selection.mailbox === slug) {
          const mailbox = next.mailboxes[account]?.data?.mailboxes.find((m) => m.slug !== slug && m.role === "inbox")?.slug ?? null;
          next = retarget(next, { account, mailbox, message: null, draft: null, hit: null });
          next = { ...next, reader: emptyReader() };
        }
        return next;
      }
      if (family === "draft") {
        const id = parts[1] ?? "";
        let next = staleListIf(staleMailboxes(s, account), (a, m) => a === account && m === "drafts");
        if (next.selection.account === account && next.selection.draft === id) {
          // A save that broke the frontmatter removes the draft too: the
          // next listing selects its file again, as an invalid row (PERSO-382).
          const list = next.messages.data;
          const path = list?.account === account ? draftItems(list).find((d) => d.id === id)?.path : undefined;
          next = { ...next, selection: { ...next.selection, draft: null }, draftFollow: path ? { account, path, gen: next.messages.gen } : null };
        }
        // The file is gone: nothing is left to edit, and no summary to show.
        // A running embedded editor stays, pane and all: the watcher also
        // removes a draft whose saved frontmatter does not parse, which is
        // what the user may be fixing in that editor, and its exit summary
        // falls back to the selection when the draft is still gone.
        const key = targetKey({ account, draft: id });
        return isRunning(next.compose[key]) ? next : composeForget(next, key);
      }
      if (family === "message") {
        const slug = parts.slice(1, -1).join("/");
        s = dropRemovedHit(s, account, slug, Number(parts[parts.length - 1]));
        if (patchCovers(s, account, slug)) return countsCovered(s, account);
        if (conversationsCover(s, account, slug)) return staleMailboxes(s, account);
        return staleListIf(staleMailboxes(s, account), (a, m) => a === account && m === slug);
      }
      return s;
    }
    case "account.state_changed": {
      const p = payload as AccountStateChangedPayload;
      let next = staleMailboxes(patchAccount(s, p.account, { runtime_state: p.state }), p.account);
      // An account that has just opened its store (PERSO-109) serves what it
      // refused while it was opening: its outbox and contacts are read again
      // too, when this window has read them, and the calendar, which the
      // daemon answered without that account, with its invitation cards.
      if (p.state === "ready") {
        if (next.outbox[p.account]) next = staleOutbox(next, p.account);
        next = staleInvitations(staleContacts(next, p.account), p.account);
      }
      return staleListIf(next, (a) => a === p.account);
    }
    case "sync.completed": {
      const p = payload as SyncCompletedPayload;
      const health = p.error === null ? "ok" : "failed";
      if (p.error !== null && p.error !== undefined) s = syncTickFailed(s, p.account);
      // The account's messages given up on (PERSO-334): replaced by a tick
      // that ran, whoever asked for it; a failed tick says nothing of them.
      else s = withGivenUp(s, p.account, p.given_up ?? []);
      // A daemon that patches every listing change sends a tick's changes of
      // the held list as patches; a tick that rolled a change back says
      // nothing of which rows, so the list is read again.
      const shown = listSelection(s);
      const patched =
        p.failed_mutations === 0 && shown.account === p.account && (patchCovers(s, p.account, shown.mailbox ?? "") || conversationsCover(s, p.account));
      const counted = staleMailboxes(patchAccount(staleInvitations(s, p.account), p.account, { sync_health: health }), p.account);
      const next = patched ? counted : staleListIf(counted, (a) => a === p.account);
      // A tick whose drains rolled a move back runs the shown search again,
      // as a `mutations.rolled_back` does (PERSO-286).
      return p.failed_mutations > 0 && next.search?.account === p.account ? rerunSearch(next) : next;
    }
    case "draft.changed":
    case "draft.invalid": {
      const { account, id, version } = payload as { account: string; id: string; version?: string };
      // The named draft's file moved: its preview, and no other, reads it
      // again; the same content version again (a push that landed) moved
      // its row's server state alone, which the list reload shows (PERSO-272).
      const key = targetKey({ account, draft: id });
      let draftRevs = s.draftRevs;
      if (typeof version !== "string" || draftRevs.seen[key] !== version) {
        const seen = { ...draftRevs.seen };
        if (typeof version === "string") seen[key] = version;
        else delete seen[key];
        draftRevs = { ...draftRevs, of: { ...draftRevs.of, [key]: (draftRevs.of[key] ?? 0) + 1 }, seen };
      }
      const next = staleListIf(staleMailboxes({ ...s, draftRevs }, account), (a, m) => a === account && m === "drafts");
      return staleConversations(next, account);
    }
    // A signature file was written, created, deleted or renamed away, here
    // or in another client; the files are global, so every account's
    // listing is stale.
    case "signature.changed":
    case "signature.removed":
      return staleAllSignatures(s);
    // The blocked senders changed, in this window or another client
    // (PERSO-261): the payload is the whole list. The mail a block moved
    // arrives as a move's counts do.
    case "sender.blocklist_changed": {
      const entries = (payload as { entries?: unknown }).entries;
      return Array.isArray(entries) ? blockedSendersReplaced(s, entries.filter((e): e is string => typeof e === "string")) : s;
    }
    // A note was set, changed, closed or cleared, in this window, another
    // client or by the agent (PERSO-315): the payload is the whole list, and
    // the shown listing is read again so each row carries its note's state,
    // except a patched conversation list, whose notes reach it as patches.
    case "note.changed": {
      const notes = (payload as { notes?: unknown }).notes;
      if (!Array.isArray(notes)) return s;
      const next = notesReplaced(s, notes as Note[]);
      return staleListIf(next, (a) => !conversationsCover(next, a));
    }
    // An account's contact index was written: by a rebuild, a sync's or a
    // send's bump, from any client. Its list is read again when the view
    // shows it.
    // An account's calendars or events moved: a sync, an answer or a
    // visibility change, from any client. The view and the account's
    // invitation cards are read again.
    case "calendar.changed": {
      const account = (payload as { account?: unknown }).account;
      return typeof account === "string" ? staleInvitations(s, account) : staleCalendar(s);
    }
    // A reminder fell due, or one was dismissed, snoozed or cleared in any
    // client (PERSO-255): the banner adds it, or reads the list again.
    case "calendar.reminder":
      return reminderFired(s, payload);
    case "calendar.reminders_changed":
      return staleReminders(s);
    // The daemon's fetch of a message's evicted body is over, stored or
    // failed (PERSO-205): a reader showing that message reads it again.
    case "message.body_fetched": {
      const { account, row_id } = payload as { account?: unknown; row_id?: unknown };
      if (typeof account !== "string" || typeof row_id !== "number") return s;
      const key = readerKey(account, row_id);
      return { ...s, bodyRevs: { ...s.bodyRevs, [key]: (s.bodyRevs[key] ?? 0) + 1 } };
    }
    case "contact.changed": {
      const account = (payload as { account?: unknown }).account;
      return typeof account === "string" ? staleContacts(s, account) : s;
    }
    case "config.invalid":
      return configInvalid(s, payload as ConfigInvalid);
    case "diagnostic.check_changed": {
      if (!isHealthCheck(payload)) return s;
      const health = withCheck(s.health, payload);
      const next = { ...s, health, healthDismissed: keptDismissals(s.healthDismissed, health) };
      // An account's check moves with a login the server rejected or took
      // again (PERSO-296), which `account.credentials` answers.
      return checkAccount(payload.name) === null ? next : { ...next, credentials: markStale(s.credentials) };
    }
    case "config.changed":
      return configChanged(
        s,
        payload as ConfigChanged,
        (st, account) => staleListIf(staleMailboxes(st, account), (a) => a === account),
        removeAccount,
      );
    // The rows the drain put back reappear in the list, and the shown search
    // of that account runs again, so a hit a move's `state.remove` dropped
    // comes back with its message (PERSO-286).
    case "mutations.rolled_back": {
      const p = payload as MutationsRolledBackPayload;
      const next = staleListIf(staleMailboxes(rolledBack(s, p), p.account), (a) => a === p.account);
      return next.search?.account === p.account ? rerunSearch(next) : next;
    }
    case "send.hold_started":
    case "send.hold_tick":
    case "send.hold_cancelled":
    case "send.hold_fired":
      return holdEvent(s, kind, payload as HoldStatus);
    case "daemon.shutting_down":
      return { ...s, shuttingDown: true };
    case "message.server_hit":
      return signal(s, serverHitSignal(payload));
    case "operation.progress": {
      const a = progressAction(payload);
      return a ? reducer(s, a) : s;
    }
    case "operation.finished": {
      const sig = finishedSignal(payload);
      if (sig.kind !== "finish") return s;
      s = endProgress(s, sig.operation_id);
      const end = { operation_id: sig.operation_id, state: sig.state, error: sig.error, result: sig.result };
      if (isSyncOperation(s, sig.operation_id)) return syncSignal(s, end);
      if (isSendOperation(s, sig.operation_id)) return sendSignal(s, end);
      if (isOutboxOperation(s, sig.operation_id)) return outboxSignal(s, end);
      if (isRsvpOperation(s, sig.operation_id)) return rsvpSignal(s, end);
      if (isInviteOperation(s, sig.operation_id)) return inviteSignal(s, end);
      if (isEventCreateOperation(s, sig.operation_id)) return eventCreateSignal(s, end);
      if (isEventChangeOperation(s, sig.operation_id)) return eventChangeSignal(s, end);
      if (isRebuildOperation(s, sig.operation_id)) return rebuildSignal(s, end);
      if (isSignInOperation(s, sig.operation_id)) return signInSignal(s, end);
      // An unknown id may be a sync, a send, a retry or an RSVP whose start
      // has not answered yet, or the search's: each holds it until its id is known.
      let next = s.syncStarting > 0 ? syncSignal(s, end) : s;
      if (sendStarting(next)) next = sendSignal(next, end);
      if (retryStarting(next)) next = outboxSignal(next, end);
      if (rsvpStarting(next)) next = rsvpSignal(next, end);
      if (inviteSending(next)) next = inviteSignal(next, end);
      if (eventCreating(next)) next = eventCreateSignal(next, end);
      if (eventChanging(next)) next = eventChangeSignal(next, end);
      if (rebuildStarting(next)) next = rebuildSignal(next, end);
      if (signInStarting(next)) next = signInSignal(next, end);
      return signal(next, sig);
    }
    default:
      return s;
  }
}

export function applyGuiEvent(s: AppState, e: GuiEvent): AppState {
  switch (e.type) {
    case "connection":
      return { ...s, connection: e.status };
    case "disconnected":
      return { ...s, disconnected: e.reason };
    case "reconnected":
      // The rebootstrapped that follows clears the banner; until then the
      // model is known to be behind.
      return { ...s, disconnected: null, resync: s.resync ?? "reconnected" };
    case "resync":
      return { ...s, resync: e.reason };
    case "rebootstrapped": {
      // Row ids are per daemon instance, and the reloaded lists are the
      // truth: nothing stays pending, and marks survive only the same instance.
      const sameInstance = s.bootstrap?.instance_id === e.bootstrap.instance_id;
      const next = settleScreen(
        rememberAccounts(
          staleReminders(
            staleAllSignatures(
              staleAllContacts(bootstrapInvites(staleCalendar(staleAllOutboxes(applyBootstrap(s, e.bootstrap))), sameInstance)),
            ),
          ),
          e.bootstrap,
        ),
        // A bootstrap with no account settles the screen only once the config has answered.
        e.bootstrap.snapshot.accounts.length > 0 || s.config.data !== null || s.config.error !== null,
      );
      // A confirmation or a picker names rows by id: another instance closes
      // it, and the forward wizard too; a draft keeps its id and file.
      const closeDialog = !sameInstance && next.dialog !== null;
      const closeCompose = !sameInstance && next.composeDialog?.kind === "forward";
      // A navigation held by the editor's question names rows by id too.
      const closeLeave = !sameInstance && next.composeLeave?.kind === "navigate";
      const closeOverlay =
        (closeDialog && next.overlay === "mutation") || (closeCompose && next.overlay === "compose") || (closeLeave && next.overlay === "compose_leave");
      // The same daemon keeps the cards of holds that ended, so a settle
      // still finds the card it reports on; the snapshot's are the live ones.
      const ended = sameInstance ? Object.fromEntries(Object.entries(s.holds).filter(([, h]) => h.state === "fired" || h.state === "cancelled")) : {};
      return signInRebootstrapped(
        {
        ...next,
        pending: {},
        holds: { ...ended, ...seedHolds(e.bootstrap.snapshot.holds) },
        marked: sameInstance ? next.marked : NO_MARKS,
        // Operation ids are per daemon instance.
        progress: sameInstance ? next.progress : {},
        // Another daemon may serve another configuration, and its
        // config.toml banner comes from its own config.get or config.invalid.
        config: markStale(next.config),
        credentials: markStale(next.credentials),
        // Events may have been missed: the list is read again while it shows.
        blockedSenders: markStale(next.blockedSenders),
        notes: markStale(next.notes),
        // A note.changed may have been missed too: a list read before tells no longer which rows carry a note.
        noteBands: { ...next.noteBands, gen: next.noteBands.gen + 1, listedFrom: Math.max(next.messages.gen, s.messages.gen + 1) },
        configProblem: sameInstance ? next.configProblem : null,
        dialog: closeDialog ? null : next.dialog,
        composeDialog: closeCompose ? null : next.composeDialog,
        composeLeave: closeLeave ? null : next.composeLeave,
        overlay: closeOverlay ? null : next.overlay,
        // A draft written while the events were missed names no draft: every preview reads its draft again.
        draftRevs: { epoch: next.draftRevs.epoch + 1, of: {}, seen: {} },
        },
        e.bootstrap,
        sameInstance,
      );
    }
    case "event":
      if (s.bootstrap && e.event.instance_id !== s.bootstrap.instance_id) return s;
      return applyEnvelope(s, e.event.kind, e.event.payload);
    case "link_intercepted":
      return {
        ...s,
        intercepted: [...s.intercepted, e.url].slice(-INTERCEPT_CAP),
        interceptNotice: e.url.source === "open_external_stub" ? s.interceptNotice : e.url,
      };
    case "operation_settled":
      s = endProgress(s, e.operation_id);
      if (e.kind === "sync") return syncSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "send" || e.kind === "send_approved") return sendSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "outbox_retry") return outboxSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "rsvp") return rsvpSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "send_invite") return inviteSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "event_create") return eventCreateSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "event_change") return eventChangeSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "contact_rebuild") return rebuildSignal(s, settledEnd(e.operation_id, e.status));
      if (e.kind === "oauth2_login") {
        return signInSignal({ ...s, credentials: markStale(s.credentials) }, settledEnd(e.operation_id, e.status));
      }
      return signal(s, settledSignal(e.operation_id, e.status));
    case "operation_dropped":
      s = endProgress(s, e.operation_id);
      if (e.kind === "sync") return syncSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "send" || e.kind === "send_approved") return sendSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "outbox_retry") return outboxSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "rsvp") return rsvpSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "send_invite") return inviteSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "event_create") return eventCreateSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "event_change") return eventChangeSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "contact_rebuild") return rebuildSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      if (e.kind === "oauth2_login") return signInSignal(s, { operation_id: e.operation_id, dropped: e.reason });
      return signal(s, { kind: "dropped", operation_id: e.operation_id, reason: e.reason });
  }
}

// ---------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------

function loaded<T>(l: Loadable<T>, gen: number, data: T): Loadable<T> {
  return { ...l, data, loadedGen: gen, error: null };
}

/** Whether two values decoded from the daemon's JSON are equal, member by member. */
function sameJson(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) {
    const bs = b as unknown[];
    return a.length === bs.length && a.every((x, i) => sameJson(x, bs[i]));
  }
  const ao = a as Record<string, unknown>;
  const bo = b as Record<string, unknown>;
  const keys = Object.keys(ao);
  return keys.length === Object.keys(bo).length && keys.every((k) => k in bo && sameJson(ao[k], bo[k]));
}

function failed<T>(l: Loadable<T>, gen: number, error: GuiError): Loadable<T> {
  return { ...l, loadedGen: gen, error };
}

/** A selector without the `/<uid>` a listed twin row carries (`Selector::for_listed`, PERSO-244). */
function selectorBase(selector: string): string {
  if (!selector.startsWith("mp://")) return selector;
  const parts = selector.slice("mp://".length).split("/");
  return parts.length > 3 ? `mp://${parts.slice(0, 3).join("/")}` : selector;
}

/**
 * A selection known only by its selector (`open_event_mail`): the row whose
 * selector matches once the twin's UID is set aside, the one with its row id
 * first, since twins share the selector's message id.
 */
function twinByBase(rows: readonly MessageListRow[], want: { row_id: number; selector: string }): MessageListRow | undefined {
  const base = selectorBase(want.selector);
  const same = rows.filter((r) => selectorBase(r.selector) === base);
  return same.find((r) => r.id === want.row_id) ?? same[0];
}

/** After a listing reload, confirm the list's selected message by message_id or drop it. */
function reverify(s: AppState, list: MessageList): AppState {
  const sel = listSelection(s);
  if (list.kind === "conversations") return reverifyConversations(s, list);
  if (list.kind === "drafts") {
    // The removed draft's file, under the name this listing gives it (PERSO-382).
    // An answer to a read sent before the file broke still names the old id:
    // the follow waits for one at least as new as the reload it asked for.
    const follow = s.draftFollow?.account === list.account && s.messages.loadedGen >= s.draftFollow.gen ? s.draftFollow : null;
    const t = follow ? { ...s, draftFollow: null } : s;
    const rows = draftItems(list);
    if (follow && (sel.draft === null || !rows.some((d) => d.id === sel.draft))) {
      const row = rows.find((d) => d.path === follow.path);
      return row || sel.draft !== null ? setListSelection(t, { ...sel, draft: row?.id ?? null }) : t;
    }
    if (sel.draft && !rows.some((d) => d.id === sel.draft)) {
      return setListSelection(t, { ...sel, draft: null });
    }
    return t;
  }
  if (!sel.message || sel.message.verified) return s;
  const want = sel.message;
  const row =
    list.rows.find((r) => r.message_id === want.message_id && r.selector === want.selector) ??
    list.rows.find((r) => r.selector === want.selector) ??
    (want.message_id === "" ? twinByBase(list.rows, want) : undefined);
  if (!row) {
    const next = setListSelection(s, { ...sel, message: null });
    return s.search ? next : { ...next, reader: emptyReader() };
  }
  return setListSelection(s, {
    ...sel,
    message: { ...want, row_id: row.id, message_id: row.message_id, selector: row.selector, verified: true },
  });
}

// ---------------------------------------------------------------------------
// The reducer
// ---------------------------------------------------------------------------

/** The intents by which the user chooses what is selected. */
const USER_SELECTION: ReadonlySet<Action["type"]> = new Set<Action["type"]>([
  "select_account",
  "select_mailbox",
  "select_message",
  "select_conversation",
  "select_draft",
  "move_selection",
  "filter_commit",
  "sidebar_enter",
  "jump_mailbox",
  "clear_selection",
  "search_local",
  "search_server",
  "search_run",
  "exit_search",
  "open_event_mail",
]);

/**
 * The intents that bring Mail back over a full-pane view: each picks a
 * mailbox, searches it, opens an outbox, or shows an embedded editor, which
 * lives in Mail's reader area. Another account keeps the view, which
 * follows the selection's account.
 */
const LEAVES_VIEW: ReadonlySet<Action["type"]> = new Set<Action["type"]>([
  "select_mailbox",
  "sidebar_enter",
  "jump_mailbox",
  "search_local",
  "search_server",
  "search_run",
  "open_outbox",
  "compose_embedded",
  "compose_show",
]);

/** A full-pane view is left for Mail: the list pane shows what it showed before. */
function toMail(s: AppState): AppState {
  return s.view === "mail" ? s : { ...s, view: "mail" };
}

/** The intents that bring the mailbox list back over the outbox view. */
const LEAVES_OUTBOX: ReadonlySet<Action["type"]> = new Set<Action["type"]>([
  "select_account",
  "select_mailbox",
  "sidebar_enter",
  "jump_mailbox",
  "search_local",
  "search_server",
  "search_run",
]);

/** The reducer; the Contacts view and the sidebar follow the selection's account after every action. */
export function reducer(s: AppState, a: Action): AppState {
  const next = followReader(followExpansion(s, followContacts(reduce(s, a))));
  return LEAVES_EDITOR.has(a.type) ? composeFollow(s, next, a) : next;
}

/**
 * A verified selection the reader does not show yet, whose headers the
 * reader's cache holds, shows them in the same commit, without a request.
 */
function followReader(s: AppState): AppState {
  const m = s.selection.message;
  const account = s.selection.account;
  if (!m || !m.verified || !account) return s;
  const key = readerKey(account, m.row_id);
  if (s.reader.key === key) return s;
  const meta = cachedMeta(s.readerCache, key);
  if (!meta) return s;
  const load = s.reader.load;
  const next: AppState = {
    ...s,
    readerCache: touchMeta(s.readerCache, key),
    reader: { key, meta, load: { ...load, data: true, loadedGen: load.gen, error: null } },
  };
  return meta.invite ? wantInvite(next, meta.account, meta.row_id) : next;
}

function reduce(s: AppState, a: Action): AppState {
  // A move inside a full-pane view moves the view's cursor, not the mail selection.
  const viewMove = a.type === "move_selection" && s.view !== "mail";
  if (s.selectionAuto && USER_SELECTION.has(a.type) && !viewMove) s = { ...s, selectionAuto: false };
  if (s.view !== "mail" && LEAVES_VIEW.has(a.type)) s = toMail(s);
  if (s.outboxView && LEAVES_OUTBOX.has(a.type)) s = closeOutbox(s);
  switch (a.type) {
    case "gui_event":
      return applyGuiEvent(s, a.event);
    case "connection_status":
      return { ...s, connection: a.status };
    case "version_info":
      return { ...s, version: a.info };
    case "theme_set":
      return s.theme === a.theme ? s : { ...s, theme: a.theme };
    case "reader_mode_set":
      return s.readerMode === a.mode ? s : { ...s, readerMode: a.mode };
    case "terminal_font_set":
      return s.terminalFont.family === a.font.family && s.terminalFont.size === a.font.size ? s : { ...s, terminalFont: a.font };
    case "draft_view_toggled":
      return { ...s, draftHtml: s.draftHtml === a.key ? null : a.key };
    case "draft_view_reset":
      return s.draftHtml === null ? s : { ...s, draftHtml: null };

    case "accounts_loaded": {
      let next: AppState = { ...s, accounts: loaded(s.accounts, a.gen, a.accounts) };
      // The answer names the default account; honour it while the selection
      // is still the one a bootstrap picked (the snapshot's first name), and
      // never over a choice the user made, even one made before this answer
      // or between a failed fetch and its retry.
      if (next.selectionAuto) {
        const def = a.accounts.find((x) => x.default)?.name;
        if (def && def !== next.selection.account) {
          const mailbox = defaultMailbox(next, def);
          next = retarget(next, { account: def, mailbox, message: null, draft: null, hit: null });
        }
      } else if (next.selection.account === null && a.accounts.length > 0) {
        // A window that started with no account (the first run) selects the
        // first one the wizard added, as a bootstrap would have.
        const def = a.accounts.find((x) => x.default)?.name ?? a.accounts[0].name;
        next = { ...retarget(next, { account: def, mailbox: defaultMailbox(next, def), message: null, draft: null, hit: null }), selectionAuto: true };
      }
      return next;
    }
    case "accounts_failed":
      return { ...s, accounts: failed(s.accounts, a.gen, a.error) };
    case "mailboxes_loaded": {
      const prev = s.mailboxes[a.account] ?? emptyLoadable<MailboxListing>();
      const next: AppState = { ...s, mailboxes: { ...s.mailboxes, [a.account]: loaded(prev, a.gen, a.listing) } };
      // An account selected before its mailboxes were known (the first run's) opens its inbox now.
      if (!next.search && next.selection.account === a.account && next.selection.mailbox === null) {
        const mailbox = defaultMailbox(next, a.account);
        if (mailbox) return retarget(next, { ...next.selection, mailbox });
      }
      return next;
    }
    case "mailboxes_failed": {
      const prev = s.mailboxes[a.account] ?? emptyLoadable<MailboxListing>();
      return { ...s, mailboxes: { ...s.mailboxes, [a.account]: failed(prev, a.gen, a.error) } };
    }
    case "messages_loaded": {
      if (a.key !== s.messages.key) return s;
      const sel = listSelection(s);
      const grouped = listsConversations(s, sel.account, sel.mailbox);
      // The conversation loader keeps one read in flight and starts the owed
      // one when the list changes after an answer: a dropped answer still
      // hands it a new `messages`, so a list stale meanwhile is read again.
      const drop = () => {
        const next = dropListAnswer(s, a.gen);
        return grouped ? { ...next, messages: { ...next.messages } } : next;
      };
      if (listAnswerIsStale(s, a.key, a.lgen, a.gen)) return drop();
      // An answer of the mode the list was in before a switch is not this list's.
      if (a.list.kind !== "drafts" && (a.list.kind === "conversations") !== grouped) return drop();
      // An answer equal to the shown list keeps its object, so nothing that
      // reads the list renders again (PERSO-272): a sync tick, an account
      // state change or another draft's save reloads a list that did not move.
      // The patches that came while the read was out, laid over its answer.
      const replayed = replayPatches(s, a.key, a.gen, a.list);
      s = replayed.s;
      const answer = overlayPending(s, replayed.list);
      const list = s.messages.data !== null && sameJson(s.messages.data, answer) ? s.messages.data : answer;
      const draftPlaces = placeDrafts(s.draftPlaces, s.messages.data, list);
      const next = { ...s, draftPlaces, messages: { ...loaded(s.messages, a.gen, list), key: s.messages.key } };
      return pickTopRow(pruneMarks(reverify(next, list), list));
    }
    case "messages_failed":
      if (a.key !== s.messages.key) return s;
      return { ...s, messages: { ...failed(s.messages, a.gen, a.error), key: s.messages.key } };
    case "conversation_mode": {
      if (conversationModeOn(s, a.account) === a.on) return s;
      const others = s.prefs.flatListAccounts.filter((name) => name !== a.account);
      const flatListAccounts = a.on ? others : [...others, a.account];
      const next: AppState = { ...s, prefs: { ...s.prefs, flatListAccounts } };
      const sel = listSelection(next);
      if (sel.account !== a.account || sel.mailbox === "drafts") return next;
      // The shown list is read again in the other shape; the selected
      // message is found again in it by its `Message-ID`.
      const message = sel.message ? { ...sel.message, verified: false } : null;
      const draft = sel.conversation?.member?.startsWith("draft:") ? null : sel.draft;
      const listed = setListSelection(
        { ...next, messages: { ...markStale(next.messages), data: null, key: next.messages.key }, expanded: {}, marked: NO_MARKS },
        { ...sel, message, draft, conversation: null },
      );
      return listed;
    }
    case "conversation_expand":
      return expand(s, a.thread_id);
    case "conversation_collapse":
      return collapse(s, a.thread_id);
    case "thread_loaded":
    case "thread_failed":
      return threadLoaded(s, a);
    case "select_conversation": {
      const item = conversationItem(s, { thread_id: a.thread_id, member: a.member });
      if (!item) return s;
      const next = selectItem(s, item);
      return a.focus ? withFocus(next, a.focus) : next;
    }
    case "reader_loaded": {
      const m = s.selection.message;
      const readerCache = cacheMeta(s.readerCache, a.key, a.cacheGen, a.meta);
      if (!m || !s.selection.account || readerKey(s.selection.account, m.row_id) !== a.key) {
        return readerCache === s.readerCache ? s : { ...s, readerCache };
      }
      const next = { ...s, readerCache, reader: { key: a.key, meta: a.meta, load: loaded(s.reader.load, a.gen, true) } };
      return a.meta.invite ? wantInvite(next, a.meta.account, a.meta.row_id) : next;
    }
    case "reader_prefetched": {
      const readerCache = cacheMeta(s.readerCache, a.key, a.cacheGen, a.meta);
      return readerCache === s.readerCache ? s : { ...s, readerCache };
    }
    case "reader_failed": {
      const m = s.selection.message;
      if (!m || !s.selection.account || readerKey(s.selection.account, m.row_id) !== a.key) return s;
      return { ...s, reader: { ...s.reader, key: a.key, load: failed(s.reader.load, a.gen, a.error) } };
    }

    case "select_account": {
      if (a.account === s.selection.account && !s.search) return s;
      s = endSearch(s);
      if (a.account === s.selection.account) return s;
      return retarget(s, { account: a.account, mailbox: defaultMailbox(s, a.account), message: null, draft: null, hit: null }, true);
    }
    case "select_mailbox": {
      const next = selectMailbox(s, a.account, a.slug);
      return a.focus ? withFocus(next, a.focus) : next;
    }
    case "select_message": {
      const next = { ...s, selection: { ...s.selection, draft: null, hit: null, message: { ...a.message, verified: true }, conversation: null } };
      return a.focus ? withFocus(next, a.focus) : next;
    }
    case "select_draft": {
      const next = { ...s, selection: { ...s.selection, message: null, hit: null, draft: a.id, conversation: null } };
      return a.focus ? withFocus(next, a.focus) : next;
    }
    case "select_hit": {
      if (!s.search?.hits.some((h) => h.key === a.key)) return s;
      const next = selectItem(s, { kind: "hit", key: a.key });
      return a.focus ? withFocus(next, a.focus) : next;
    }
    case "move_selection": {
      // A full-pane view moves its own cursor, once its unit gives it one.
      if (s.view === "calendar") return moveCalendarCursor(s, a.to, a.relative);
      if (s.view === "contacts") return moveContactsCursor(s, a.to, a.relative);
      if (s.view !== "mail") return s;
      if (s.outboxView) return moveOutboxCursor(s, a.to, a.relative);
      const items = visibleItems(s);
      if (items.length === 0) return s;
      const cur = currentIndex(s, items);
      let idx: number;
      if (a.to === "first") idx = 0;
      else if (a.to === "last") idx = items.length - 1;
      else if (a.relative) idx = cur < 0 ? (a.to > 0 ? 0 : items.length - 1) : cur + a.to;
      else idx = a.to;
      idx = Math.max(0, Math.min(items.length - 1, idx));
      const next = selectItem(s, items[idx]);
      const readerAhead = idx < cur ? -1 : idx > cur ? 1 : s.readerAhead;
      return { ...next, focusSeq: next.focusSeq + 1, readerAhead };
    }
    case "move_sidebar_cursor": {
      const entries = sidebarEntries(s);
      if (entries.length === 0) return s;
      const c = s.sidebarCursor ?? (s.selection.account && s.selection.mailbox ? { account: s.selection.account, slug: s.selection.mailbox } : null);
      const cur = c ? entries.findIndex((e) => e.account === c.account && e.slug === c.slug) : -1;
      const idx = Math.max(0, Math.min(entries.length - 1, cur < 0 ? 0 : cur + a.delta));
      return { ...s, sidebarCursor: entries[idx], focusSeq: s.focusSeq + 1 };
    }
    case "sidebar_enter": {
      const c = s.sidebarCursor;
      if (!c) return withFocus(s, "list");
      return withFocus(selectMailbox(s, c.account, c.slug), "list");
    }
    case "jump_mailbox": {
      const account = s.selection.account ?? accountNames(s)[0];
      if (!account) return s;
      const slug = mailboxSlugs(s, account)[a.index];
      if (!slug) return s;
      return withFocus(selectMailbox(s, account, slug), "list");
    }
    // `ga` (ticket 0147): the account picker, which switches through `select_account`.
    case "open_account_picker":
      return accountNames(s).length < 2 ? s : reduce(s, { type: "overlay", overlay: "account_picker" });
    case "toggle_account_expanded":
      return { ...s, sidebarExpanded: { ...s.sidebarExpanded, [a.account]: !accountExpanded(s, a.account) } };
    // The picker on the current account: it drops a hand collapse, since the
    // header takes no key and a collapsed selection leaves j/k no stop.
    case "expand_account": {
      if (s.sidebarExpanded[a.account] !== false) return s;
      const sidebarExpanded = { ...s.sidebarExpanded };
      delete sidebarExpanded[a.account];
      return { ...s, sidebarExpanded };
    }

    case "focus":
      return withFocus(s, a.pane);
    case "pane_focused": {
      // The DOM focus already moved (a click, a native Tab): record it
      // without asking the DOM to follow again.
      if (s.focus === a.pane) return s;
      return { ...s, focus: a.pane, history: [...s.history, s.focus].slice(-HISTORY_CAP) };
    }
    case "cycle_focus": {
      const panes = viewPanes(s);
      const i = panes.indexOf(s.focus);
      const pane = panes[(i + a.dir + panes.length) % panes.length];
      return { ...withFocus(s, pane), zoomed: false };
    }
    case "back": {
      const history = [...s.history];
      let pane = history.pop();
      // A full-pane view has no reader to go back to.
      while (pane === "reader" && s.view !== "mail") pane = history.pop();
      if (!pane) return reducer(s, { type: "up" });
      return { ...s, focus: pane, history, focusSeq: s.focusSeq + 1 };
    }
    case "up": {
      // The hierarchical parent: reader to list, list to sidebar.
      if (s.focus === "reader") return withFocus(s, "list");
      if (s.focus === "list") return withFocus(s, "sidebar");
      return s;
    }
    case "clear_selection":
      if (s.view !== "mail") return withFocus(toMail(s), "list");
      if (s.focus === "reader") return withFocus(s, "list");
      if (s.outboxView) return withFocus(closeOutbox(s), "list");
      if (s.search) return withFocus(endSearch(s), "list");
      return {
        ...s,
        messages: s.messages.pickTop ? { ...s.messages, pickTop: false } : s.messages,
        selection: { ...s.selection, message: null, draft: null, hit: null, conversation: null },
        reader: emptyReader(),
      };
    case "toggle_zoom":
      if (s.focus === "sidebar") return s;
      return { ...s, zoomed: !s.zoomed };
    case "toggle_sidebar":
      return { ...s, prefs: { ...s.prefs, sidebarCollapsed: !s.prefs.sidebarCollapsed } };
    case "set_sidebar_open":
      return { ...s, prefs: { ...s.prefs, sidebarCollapsed: !a.open } };
    case "set_list_width": {
      const px = Math.round(Math.max(LIST_WIDTH_MIN, Math.min(LIST_WIDTH_MAX, a.px)));
      return px === s.prefs.listWidth ? s : { ...s, prefs: { ...s.prefs, listWidth: px } };
    }
    case "set_layout":
      return a.layout === s.layout ? s : { ...s, layout: a.layout };
    case "switch_view": {
      // Leaving Mail ends a search, as choosing a mailbox does; the
      // selection, the marks and the outbox view wait for Mail's return.
      const next = a.view === "mail" ? toMail(s) : { ...endSearch(s), view: a.view, zoomed: false };
      // No event says a contact index changed: the list is read on every open.
      // The configuration is read on every open too, in case config.toml was
      // edited and reloaded by another client with no event this window saw.
      const opened =
        a.view === "contacts" ? reopenContacts(next) : a.view === "settings" ? openSettings(next) : a.view === "calendar" ? openCalendar(next) : next;
      return withFocus(opened, "list");
    }
    case "overlay":
      return {
        ...s,
        overlay: a.overlay,
        dialog: a.overlay === "mutation" ? s.dialog : null,
        composeDialog: a.overlay === "compose" ? s.composeDialog : null,
        attachDialog: a.overlay === "attachments" ? s.attachDialog : null,
        rsvpDialog: a.overlay === "rsvp" ? s.rsvpDialog : null,
        inviteDialog: a.overlay === "invite" ? s.inviteDialog : null,
        eventDialog: a.overlay === "event" ? s.eventDialog : null,
        eventRemoveDialog: a.overlay === "event_remove" ? s.eventRemoveDialog : null,
        eventScopeDialog: a.overlay === "event_scope" ? s.eventScopeDialog : null,
        serverSearchDialog: a.overlay === "server_search" ? s.serverSearchDialog : null,
        signaturesDialog: a.overlay === "signatures" ? s.signaturesDialog : null,
        blockDialog: a.overlay === "block_sender" ? s.blockDialog : null,
        notePrompt: a.overlay === "note_prompt" ? s.notePrompt : null,
        passwordDialog: a.overlay === "password" ? s.passwordDialog : null,
        accountWizard: a.overlay === "account_wizard" ? s.accountWizard : null,
        composeLeave: a.overlay === "compose_leave" ? s.composeLeave : null,
      };
    case "open_dialog":
      return { ...s, overlay: "mutation", dialog: a.dialog, composeDialog: null, attachDialog: null, rsvpDialog: null, inviteDialog: null, signaturesDialog: null };
    case "open_compose": {
      const next: AppState = { ...s, overlay: "compose", composeDialog: a.dialog, dialog: null, attachDialog: null, rsvpDialog: null, inviteDialog: null, signaturesDialog: null };
      // The new-draft and forward wizards' signature select reads the listing again.
      return a.dialog.kind === "new" || a.dialog.kind === "forward" ? wantSignatures(next, a.dialog.account) : next;
    }
    case "open_attachments":
      return { ...s, overlay: "attachments", attachDialog: a.dialog, dialog: null, composeDialog: null, rsvpDialog: null, inviteDialog: null, signaturesDialog: null };
    case "save_dir":
      return a.dir.trim() ? { ...s, saveDir: a.dir.trim() } : s;
    case "hit_fetch_started":
      return s.fetching.includes(a.key) ? s : { ...s, fetching: [...s.fetching, a.key] };
    case "hit_fetched":
      return hitFetched({ ...s, fetching: s.fetching.filter((k) => k !== a.key) }, a.key, a.outcome);
    case "hit_fetch_failed": {
      const next = { ...s, fetching: s.fetching.filter((k) => k !== a.key) };
      return pushNotice(next, { kind: "failed", account: s.search?.account ?? null, text: `Fetch failed: ${a.error.message}`, rows: [] });
    }
    case "compose_opening":
      return composeOpening(s, a.account, a.draftId, a.path);
    case "compose_editing":
      return composeExternal(s, a.account, a.draftId, "editing", { editor: a.editor, message: null });
    case "compose_failed": {
      const key = targetKey({ account: a.account, draft: a.draftId });
      const name = s.compose[key]?.name ?? a.draftId;
      const next = composeExternal(s, a.account, a.draftId, "error", { message: a.error.message });
      return pushNotice(next, { kind: "compose_failed", account: a.account, text: `The editor did not open ${name}: ${a.error.message}` });
    }
    case "compose_done":
      return composeForget(s, targetKey({ account: a.account, draft: a.draftId }));
    case "compose_embedded":
      return composeEmbedded(s, a.account, a.draftId, a.path, a.view);
    case "compose_started": {
      const key = targetKey({ account: a.account, draft: a.draftId });
      const c = embeddedAt(s, key, a.spawn);
      if (!c) return s;
      return { ...s, compose: { ...s.compose, [key]: { ...c, session: a.session, editor: a.editor } } };
    }
    case "compose_spawn_failed": {
      const key = targetKey({ account: a.account, draft: a.draftId });
      const c = embeddedAt(s, key, a.spawn);
      if (!c) return s;
      const next: AppState = {
        ...s,
        compose: { ...s.compose, [key]: { ...c, status: { kind: "failed" }, message: a.error.message } },
        composeShown: s.composeShown === key ? null : s.composeShown,
      };
      return pushNotice(next, { kind: "compose_failed", account: a.account, text: `The editor did not open ${c.name}: ${a.error.message}` });
    }
    case "compose_exited":
      return composeExited(s, a);
    case "compose_show":
      return withFocus(s, "reader");
    case "compose_summary_closed":
      return s.composeShown && !(s.composeShown in s.compose) ? { ...s, composeShown: null } : s;
    case "compose_close_requested":
      return { ...closeDialogs(s), overlay: "compose_leave", composeLeave: { kind: "close" } };
    case "compose_leave_keep":
    case "compose_leave_close": {
      const leave = s.composeLeave;
      let next: AppState = { ...s, overlay: null, composeLeave: null };
      if (leave?.kind !== "navigate") return next;
      const shown = next.composeShown;
      next = a.type === "compose_leave_close" && shown ? composeForget(next, shown) : { ...next, composeShown: null };
      return reducer(next, leave.action);
    }
    case "activity":
      return pushNotice(s, { kind: a.kind, account: a.account, text: a.text, rows: a.rows ?? [] });
    case "filter":
      return { ...s, filter: a.text };
    case "filter_commit": {
      const items = visibleItems(s);
      const next = items.length > 0 && currentIndex(s, items) < 0 ? selectItem(s, items[0]) : s;
      return withFocus(next, "list");
    }
    case "filter_clear":
      return withFocus({ ...s, filter: "" }, "list");
    case "notice":
      return withNotice(s, a.text, a.level);
    case "toggle_activity_hidden":
      return { ...s, prefs: { ...s.prefs, activityHidden: !s.prefs.activityHidden } };
    case "palette_ran": {
      if (s.prefs.paletteRecent[0] === a.id) return s;
      const paletteRecent = [a.id, ...s.prefs.paletteRecent.filter((id) => id !== a.id)].slice(0, PALETTE_RECENT_MAX);
      return { ...s, prefs: { ...s.prefs, paletteRecent } };
    }
    case "error":
      return { ...s, lastError: a.error };

    case "search_local":
      return withFocus({ ...startSearch(s, "local", a.query), marked: NO_MARKS }, "list");
    case "search_local_loaded": {
      const search = s.search;
      if (!search || search.seq !== a.seq || search.mode !== "local") return s;
      // A hit whose row is on its way out of its mailbox is not shown again.
      const hits = a.hits
        .map((h) => localHit(search.account, h))
        .filter((h) => {
          const e = h.row_id === null ? undefined : s.pending[targetKey({ account: h.account, row_id: h.row_id })];
          return !e?.leave;
        });
      const echoed = { ...search.echoed, local: hits.length > 0 ? a.order : null };
      return afterLocalPass({ ...s, search: { ...search, status: "done", hits, echoed } });
    }
    case "search_local_failed": {
      const search = s.search;
      if (!search || search.seq !== a.seq || search.mode !== "local") return s;
      return afterLocalPass({ ...s, search: { ...search, status: "failed", error: a.error.message } });
    }
    case "search_local_rerouted":
      return localRerouted(s, a.seq, a.mailbox);
    case "open_server_search":
      return openServerSearch(s);
    case "search_run":
      return withFocus({ ...runForm(s, a.run), marked: NO_MARKS }, "list");
    case "search_server":
      return withFocus({ ...startSearch(s, "server", a.query), marked: NO_MARKS }, "list");
    case "search_server_started":
      return serverStarted(s, a.seq, a.operation_id);
    case "search_server_failed": {
      const search = s.search;
      if (!search || search.seq !== a.seq || search.mode !== "server" || search.status !== "searching") return s;
      return { ...s, search: { ...search, status: "failed", error: a.error.message, early: [] } };
    }
    case "search_server_cancelled": {
      const search = s.search;
      if (!search || search.operationId !== a.operation_id || search.status !== "running") return s;
      // The Rust layer stops awaiting a cancelled id, so no finish follows.
      return { ...s, search: { ...search, status: a.outcome === "cancelled" ? "cancelled" : "done" } };
    }
    case "exit_search":
      return s.search ? withFocus(endSearch(s), "list") : s;
    case "search_order":
      return orderSearch(s, a.order);
    case "intercepted_fetched": {
      const seen = new Set(s.intercepted.map((u) => `${u.at}|${u.source}|${u.url}`));
      const fresh = a.urls.filter((u) => !seen.has(`${u.at}|${u.source}|${u.url}`));
      if (fresh.length === 0) return s;
      return { ...s, intercepted: [...s.intercepted, ...fresh].slice(-INTERCEPT_CAP) };
    }
    case "dismiss_check":
      // Keyed by the status and the detail shown, so a line that changed
      // under the click, a warning turned failure included, is not hidden in
      // its new form.
      return s.health.some((c) => c.name === a.name && c.status === a.status && c.detail === a.detail)
        ? { ...s, healthDismissed: { ...s.healthDismissed, [a.name]: { status: a.status, detail: a.detail } } }
        : s;
    case "dismiss_intercept":
      // The notice names the link it is for: a timer armed for an older link
      // must not clear a newer one that replaced it in the same flush.
      return s.interceptNotice === a.entry ? { ...s, interceptNotice: null } : s;

    case "mutation_apply": {
      const before = visibleItems(s);
      let next = applyMutation(s, a.batch, a.kind, a.targets, a.destination ?? null, a.value ?? null);
      if (!leaves(a.kind)) return next;
      const gone = new Set(a.targets.map(targetKey));
      // In a conversation list a row leaves when its last member here did,
      // and a member when it did: whatever the list no longer shows. A
      // vanished row's mark goes with it, since the batch's later `mark_set`
      // unmarks only the headers still shown.
      if (!s.search && s.messages.data?.kind === "conversations") {
        const account = shownAccount(s);
        const after = new Set(visibleItems(next).map((it) => itemKey(account, it)));
        const vanished = new Set<string>();
        for (const it of before) if (!after.has(itemKey(account, it))) vanished.add(itemKey(account, it));
        for (const k of vanished) gone.add(k);
        if ([...vanished].some((k) => next.marked.keys.has(k))) {
          const keys = new Set([...next.marked.keys].filter((k) => !vanished.has(k)));
          const anchor = next.marked.anchor !== null && vanished.has(next.marked.anchor) ? null : next.marked.anchor;
          next = { ...next, marked: { keys, anchor } };
        }
      }
      next = cursorAfterLeave(next, before, gone);
      // The mailbox list's own selection, kept under a search, lets go too.
      const kept = next.search?.restore.selection;
      if (kept?.message && kept.account && gone.has(targetKey({ account: kept.account, row_id: kept.message.row_id }))) {
        next = setListSelection(next, { ...kept, message: null });
      }
      return next;
    }
    case "mutation_settled":
      return settleMutation(s, a.batch, a.kind, a.account, a.done, a.failed, a.value ?? null, a.moved_to ?? null);
    case "mutation_failed": {
      const failed = a.targets.map((target) => ({ target, reason: a.error.message }));
      return settleMutation(s, a.batch, a.kind, a.account, [], failed, null, null);
    }
    case "hold_cancel_requested":
      return holdCancelRequested(s, a.operation_id);
    case "hold_cancel_answered":
      return holdCancelAnswered(s, a.operation_id, a.cancelled);
    case "hold_cancel_failed":
      return holdCancelFailed(s, a.operation_id, a.error.message);
    case "dismiss_hold":
      return dismissHold(s, a.operation_id);
    case "sync_requested":
      return syncRequested(s);
    case "sync_started":
      return syncStarted(s, a.operation_id, a.account, a.mode);
    case "sync_failed":
      return syncStartFailed(s, a.account, a.error.message);
    case "send_requested":
      return sendRequested(s, { token: a.token, kind: a.kind, account: a.account, drafts: a.drafts, subject: a.subject });
    case "send_started":
      return sendStarted(s, a.token, a.operation_id, a.held);
    case "send_failed":
      return sendStartFailed(s, a.token, a.error.message, a.invalid);
    case "dismiss_notice":
      return s.activity.some((n) => n.id === a.id) ? { ...s, activity: s.activity.filter((n) => n.id !== a.id) } : s;
    case "operation_progress":
      return { ...s, progress: { ...s.progress, [a.operation_id]: a.progress } };
    case "dismiss_all_notices":
      return s.activity.length > 0 ? { ...s, activity: [] } : s;
    case "open_outbox":
      return withFocus(openOutbox(endSearch(s), a.account), "list");
    case "close_outbox":
      return s.outboxView ? withFocus(closeOutbox(s), "list") : s;
    case "outbox_loaded":
      return outboxLoaded(s, a.account, a.gen, a.listing);
    case "outbox_failed":
      return outboxFailed(s, a.account, a.gen, a.error);
    case "outbox_select":
      return selectOutboxRow(s, a.row_id);
    case "outbox_action_requested":
      return outboxActionRequested(s, { token: a.token, kind: a.kind, account: a.account, row_id: a.row_id });
    case "outbox_retry_started":
      return outboxRetryStarted(s, a.token, a.operation_id);
    case "outbox_discarded":
      return outboxDiscarded(s, a.token, a.message_id);
    case "outbox_action_failed":
      return outboxActionFailed(s, a.token, a.error.message);
    case "calendar_loaded":
      return calendarLoaded(s, a.gen, a.load);
    case "calendar_failed":
      return calendarFailed(s, a.gen, a.error);
    case "calendars_loaded":
      return calendarsLoaded(s, a.gen, a.calendars);
    case "calendars_failed":
      return calendarsFailed(s, a.gen, a.error);
    case "calendar_select":
      return selectCalendarEntry(s, a.key);
    case "calendar_go_to":
      return calendarGoTo(s, a.day);
    case "calendar_shift":
      return calendarShift(s, a.forward);
    case "calendar_layout":
      return calendarSetLayout(s, a.layout);
    case "calendar_toggle_calendars":
      return toggleCalendarsPanel(s);
    case "reminders_loaded":
      return remindersLoaded(s, a.gen, a.reminders);
    case "reminders_failed":
      return remindersFailed(s, a.gen, a.error);
    case "reminder_decided":
      return reminderDecided(s, a.account, a.event);
    case "reminder_open":
      return openReminderEvent(reducer(s, { type: "switch_view", view: "calendar" }), a.account, a.event, a.start);
    case "mail_open": {
      // A click on a new-mail notification (PERSO-305): the Mail view on the
      // account's Inbox, the list focused; an account the window does not
      // know (removed since) has no mailbox and only brings the Mail view.
      const mail = reduce(s, { type: "switch_view", view: "mail" });
      const inbox = defaultMailbox(mail, a.account);
      return inbox === null ? mail : reduce(mail, { type: "select_mailbox", account: a.account, slug: inbox, focus: "list" });
    }
    case "calendar_refresh":
      return refreshCalendar(s);
    case "open_event_mail": {
      // The view switch first, so Mail's own return runs; then the mailbox
      // and the message, which the list confirms by its selector once read.
      const mail = reduce(s, { type: "switch_view", view: "mail" });
      const message = { row_id: a.row_id, message_id: "", selector: a.selector, verified: false };
      const next = retarget(mail, { ...listSelection(mail), account: a.account, mailbox: a.mailbox, message, draft: null, hit: null, conversation: null });
      // The list is read again even when it is the one shown, which is what confirms the message.
      return { ...next, messages: { ...next.messages, gen: next.messages.gen + 1 }, reader: emptyReader() };
    }
    case "invite_loaded":
      return inviteLoaded(s, a.key, a.gen, a.card);
    case "invite_failed":
      return inviteFailed(s, a.key, a.gen, a.error);
    case "invite_refusal_loaded":
      return inviteRefusalLoaded(s, a.account, a.refusal);
    case "open_rsvp":
      return openRsvpDialog(s, a.dialog);
    case "rsvp_requested":
      return rsvpRequested(s, { token: a.token, account: a.account, event: a.event, response: a.response, summary: a.summary });
    case "rsvp_started":
      return rsvpStarted(s, a.token, a.operation_id);
    case "rsvp_failed":
      return rsvpStartFailed(s, a.token, a.error.message);
    case "open_invite":
      return openInviteDialog(s, a.account);
    case "invite_send_requested":
      return inviteSendRequested(s, { token: a.token, account: a.account, subject: a.subject });
    case "invite_send_started":
      return inviteSendStarted(s, a.token, a.operation_id);
    case "invite_send_failed":
      return inviteSendFailed(s, a.token);
    case "open_event_form":
      return openEventDialog(s, a.dialog);
    case "event_create_requested":
      return eventCreateRequested(s, { token: a.token, account: a.account, summary: a.summary, dialog: a.dialog });
    case "event_create_started":
      return eventCreateStarted(s, a.token, a.operation_id, a.transaction_id);
    case "event_create_failed":
      return eventCreateFailed(s, a.token);
    case "open_event_remove":
      return openEventRemove(s, a.dialog);
    case "open_event_scope":
      return openEventScope(s, a.dialog);
    case "open_event_series_form":
      return openEventSeriesForm(s, a.chosen, a.dialog);
    case "event_change_requested":
      return eventChangeRequested(s, { token: a.token, account: a.account, summary: a.summary, kind: a.kind, dialog: a.dialog, removal: a.removal });
    case "event_change_started":
      return eventChangeStarted(s, a.token, a.operation_id);
    case "event_change_failed":
      return eventChangeFailed(s, a.token);
    case "contacts_loaded":
      return contactsLoaded(s, a.account, a.gen, a.search);
    case "contacts_failed":
      return contactsFailed(s, a.account, a.gen, a.error);
    case "contacts_select":
      return selectContact(s, a.address);
    case "contacts_query":
      return setContactsQuery(s, a.query);
    case "contacts_searching":
      return setContactsSearching(s, a.searching);
    case "rebuild_requested":
      return rebuildRequested(s, { token: a.token, account: a.account });
    case "rebuild_started":
      return rebuildStarted(s, a.token, a.operation_id);
    case "rebuild_failed":
      return rebuildStartFailed(s, a.token, a.error.message);
    case "open_signatures":
      return openSignaturesDialog(s, a.account);
    case "signatures_loaded":
      return signaturesLoaded(s, a.account, a.gen, a.listing);
    case "signatures_failed":
      return signaturesFailed(s, a.account, a.gen, a.error);
    case "signatures_changed":
      return staleAllSignatures(s);
    case "open_block_sender":
      return { ...s, overlay: "block_sender", blockDialog: a.dialog };
    case "open_blocked_senders":
      return openBlockedSenders(s);
    case "blocked_senders_loaded":
      return blockedSendersLoaded(s, a.gen, a.entries);
    case "blocked_senders_failed":
      return blockedSendersFailed(s, a.gen, a.error);
    case "blocked_senders_set":
      return blockedSendersReplaced(s, a.entries);
    case "open_note_prompt":
      return { ...s, overlay: "note_prompt", notePrompt: a.prompt };
    case "note_prompt_pick":
      return s.notePrompt ? { ...s, notePrompt: { ...s.notePrompt, step: "text", preset: a.preset, send: a.send } } : s;
    case "open_notes_list":
      return openNotesList(s);
    case "notes_loaded":
      return notesLoaded(s, a.gen, a.notes);
    case "notes_failed":
      return notesFailed(s, a.gen, a.error);
    case "note_band_loaded":
      return bandLoaded(s, a.selector, a.gen, a.note);
    case "toggle_noted_only": {
      // The cursor stays where it is when its row stays; the list re-renders around it.
      return { ...s, notedOnly: !s.notedOnly };
    }
    case "open_note_mail": {
      // As the calendar's Open mail: Mail, the mailbox, then the message,
      // which the list confirms by its selector once read.
      const mail = reduce({ ...s, overlay: null, notePrompt: null }, { type: "switch_view", view: "mail" });
      const message = { row_id: -1, message_id: a.message_id, selector: a.selector, verified: false };
      const next = retarget(mail, { ...listSelection(mail), account: a.account, mailbox: a.mailbox, message, draft: null, hit: null, conversation: null });
      return { ...next, messages: { ...next.messages, gen: next.messages.gen + 1 }, reader: emptyReader() };
    }
    case "open_note_draft": {
      const mail = reduce({ ...s, overlay: null, notePrompt: null }, { type: "switch_view", view: "mail" });
      const next = retarget(mail, { ...listSelection(mail), account: a.account, mailbox: "drafts", message: null, draft: a.id, hit: null, conversation: null });
      return { ...next, messages: { ...next.messages, gen: next.messages.gen + 1 }, reader: emptyReader() };
    }
    case "agent_open":
      return agentOpened(s, a);
    case "agent_status":
      return agentStatus(s, a.spawn, a.status);
    case "agent_toggle":
      return s.agent ? { ...s, agent: { ...s.agent, shown: !s.agent.shown } } : s;
    case "agent_close":
      return { ...s, agent: null };
    case "config_loaded":
      return settleScreen(configLoaded(s, a.gen, a.snapshot), s.bootstrap !== null);
    case "config_failed":
      return settleScreen(configFailed(s, a.gen, a.error), s.bootstrap !== null);
    case "credentials_loaded":
      return { ...s, credentials: { ...s.credentials, data: a.credentials, loadedGen: a.gen, error: null } };
    case "credentials_failed":
      return { ...s, credentials: { ...s.credentials, loadedGen: a.gen, error: a.error } };
    case "config_reloaded":
      return { ...s, notice: a.text };
    case "open_password":
      return openPasswordDialog(s, { account: a.account, kind: a.kind });
    case "close_password":
      // The password is stored, so the card's "not set" is read again.
      return { ...closePasswordDialog(s, { account: a.account, kind: a.kind }), credentials: markStale(s.credentials) };
    case "open_account_wizard":
      return openAccountWizard(s, a.preset ?? "imap");
    case "sign_in_requested":
      return signInRequested(s, a.token, a.account, a.candidate ?? false);
    case "sign_in_started":
      return signInStarted(s, a.token, a.operation_id);
    case "sign_in_failed":
      return signInStartFailed(s, a.token, a.error.message);
    case "sign_in_cancelling":
      return signInCancelling(s);
    case "sign_in_closed":
      return signInClosed(s);
    case "update_available":
      return updateFound(s, a.update);
    case "update_checked":
      return updateChecked(s, a.check, a.manual);
    case "update_status":
      return updateStatusRead(s, a.status);
    case "update_install_started":
      return updateInstallStarted(s, a.version);
    case "update_progress":
      return updateProgressed(s, a.progress);
    case "update_installed":
      return updateInstalled(s);
    case "update_install_failed":
      return updateInstallFailed(s, a.reason);
    case "update_later":
      return updateLater(s);
    case "update_dismiss":
      return updateFailureDismissed(s);
    case "update_restart_asked":
      return { ...closeDialogs(s), overlay: "compose_leave", composeLeave: { kind: "restart" } };
    case "mark_toggle":
    case "mark_set":
    case "mark_range":
    case "mark_all":
    case "mark_clear":
      return marks(s, a);
  }
}

export { isStale };
