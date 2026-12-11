// One typed wrapper per Tauri command (clients/desktop/docs/rust-layer.md).
// Arguments and results are snake_case exactly as the Rust layer takes and
// answers them. A rejected promise carries a GuiError (see asGuiError).

import { invoke, type Channel } from "@/lib/tauri";
import type {
  AccountCredentials,
  BlockedSenders,
  Bootstrap,
  CalendarFreeBusyParams,
  CalendarFreeBusyResult,
  CalendarInfo,
  CalendarReminder,
  CalendarViewResult,
  DraftCreated,
  DraftKind,
  DraftLocation,
  DraftMessage,
  DraftPreview,
  DraftResolved,
  DraftValidation,
  EventCreateParams,
  EventCreateStarted,
  EventGetResult,
  EventProposedTime,
  EventUpdateParams,
  HoldListing,
  MessageAttachment,
  Note,
  NoteCleared,
  NoteExport,
  NoteListing,
  NoteLookup,
  NotePresets,
  NoteSetManyParams,
  NoteSetParams,
  OutboxListing,
  SenderBlocked,
  SenderUnblocked,
  ThreadListing,
} from "@/protocol/types";
import type {
  AccountDraft,
  AccountInfo,
  AgentSendOutcome,
  AgentSettings,
  CancelOutcome,
  ConfigInitialised,
  ConfigSnapshot,
  ConfigSwap,
  ConnectionStatus,
  ContactSearch,
  DraftAttachments,
  DraftDiscardBatch,
  DraftHeaders,
  DraftStatusBatch,
  EditorLaunch,
  EditorSetting,
  ExportedMessage,
  FetchOutcome,
  FixtureSimulation,
  GuiEvent,
  HoldCancelled,
  InterceptedUrl,
  InviteCard,
  InviteRefusal,
  LocalSearchAnswer,
  LocalSearchParams,
  MailboxListing,
  MessageList,
  MessageMeta,
  MessageSource,
  MessageText,
  MutationBatch,
  OpenedFile,
  OperationStarted,
  OutboxDiscarded,
  SavedAttachments,
  SearchForm,
  SearchPlan,
  ProbeAnswer,
  ProbeCheck,
  SecretKind,
  SecretStored,
  SendStarted,
  ServerSearchParams,
  SettingKey,
  SignatureFile,
  SignatureListing,
  SyncMode,
  UpdateCheck,
  UpdateProgress,
  UpdateStatus,
  VcardDraft,
  VersionInfo,
} from "@/lib/gui-types";

export const subscribeEvents = (on_event: Channel<GuiEvent>): Promise<void> =>
  invoke<void>("subscribe_events", { on_event });

export const connectionStatus = (): Promise<ConnectionStatus> =>
  invoke<ConnectionStatus>("connection_status");

export const retryConnect = (): Promise<void> => invoke<void>("retry_connect");

export const bootstrap = (): Promise<Bootstrap> => invoke<Bootstrap>("bootstrap");

export const listAccounts = (): Promise<AccountInfo[]> => invoke<AccountInfo[]>("list_accounts");

export const listMailboxes = (account: string): Promise<MailboxListing> =>
  invoke<MailboxListing>("list_mailboxes", { account });

/**
 * A mailbox's contents; with `conversations`, one row per conversation
 * (`message.list_conversations`, ticket 0142), Drafts excepted.
 */
export const listMessages = (account: string, mailbox: string, conversations = false): Promise<MessageList> =>
  invoke<MessageList>("list_messages", { account, mailbox, conversations });

/**
 * The members of the conversation of `row_id`, the expansion under its row:
 * the copies in `mailbox` where there are two, and the drafts that answer it.
 */
export const messageThread = (account: string, row_id: number, mailbox: string): Promise<ThreadListing> =>
  invoke<ThreadListing>("message_thread", { account, row_id, mailbox });

/** The reader's text of a row, its head of `body_limit` bytes when one is given (`truncated` says it was cut). */
export const messageText = (account: string, row_id: number, body_limit?: number): Promise<MessageText> =>
  invoke<MessageText>("message_text", { account, row_id, body_limit: body_limit ?? null });

export const messageHtmlMeta = (account: string, row_id: number): Promise<MessageMeta> =>
  invoke<MessageMeta>("message_html_meta", { account, row_id });

export const searchLocal = (params: LocalSearchParams): Promise<LocalSearchAnswer> =>
  invoke<LocalSearchAnswer>("search_local", { params });

/** The Server Search form as a query, built by `mp-core`'s parser; no daemon call. */
export const searchQuery = (form: SearchForm): Promise<SearchPlan> => invoke<SearchPlan>("search_query", { form });

export const searchServerStart = (params: ServerSearchParams): Promise<{ operation_id: string }> =>
  invoke<{ operation_id: string }>("search_server_start", { params });

export const searchServerCancel = (
  operation_id: string,
): Promise<"cancelled" | "already_settled"> =>
  invoke<"cancelled" | "already_settled">("search_server_cancel", { operation_id });

/**
 * Cancel an operation this window awaits by id: a contact rebuild, an RSVP,
 * an invitation send or a sign-in. It stays awaited until its `cancelled`
 * finish, which ends it the way every other end does; one that already
 * ended answers `already_settled`.
 */
export const operationCancel = (operation_id: string): Promise<CancelOutcome> =>
  invoke<CancelOutcome>("operation_cancel", { operation_id });

// Mutations take a list of row ids, one call per id in the list's order, all with
// `settle: false`; a row the daemon refused is in `failed` and the rest go ahead.

export const messageArchive = (account: string, row_ids: number[]): Promise<MutationBatch> =>
  invoke<MutationBatch>("message_archive", { account, row_ids });

export const messageDelete = (account: string, row_ids: number[]): Promise<MutationBatch> =>
  invoke<MutationBatch>("message_delete", { account, row_ids });

export const messageMove = (
  account: string,
  row_ids: number[],
  destination: string,
): Promise<MutationBatch> =>
  invoke<MutationBatch>("message_move", { account, row_ids, destination });

export const messageSetFlag = (
  account: string,
  row_ids: number[],
  flagged: boolean,
): Promise<MutationBatch> =>
  invoke<MutationBatch>("message_set_flag", { account, row_ids, flagged });

export const messageSetRead = (
  account: string,
  row_ids: number[],
  read: boolean,
): Promise<MutationBatch> =>
  invoke<MutationBatch>("message_set_read", { account, row_ids, read });

export const draftDiscard = (account: string, ids: string[]): Promise<DraftDiscardBatch> =>
  invoke<DraftDiscardBatch>("draft_discard", { account, ids });

// Drafts and the editor (docs/rust-layer.md, "Drafts and the editor"). Every
// write answers the file's absolute path; the watcher's `draft.changed` or
// `draft.invalid` then reaches the frontend, and the commands publish nothing.

/** `name` is the file name; the daemon writes `headers` and the inline `body`, above the signature. */
export const draftCreate = (
  account: string,
  name: string,
  opts: { signature?: string; no_signature?: boolean; headers?: DraftHeaders; body?: string } = {},
): Promise<DraftCreated> =>
  invoke<DraftCreated>("draft_create", {
    account,
    name,
    signature: opts.signature ?? null,
    no_signature: opts.no_signature ?? null,
    headers: opts.headers ?? null,
    body: opts.body ?? null,
  });

export const draftReply = (
  account: string,
  row_id: number,
  all: boolean,
  headers?: DraftHeaders,
): Promise<DraftCreated> =>
  invoke<DraftCreated>("draft_reply", { account, row_id, all, headers: headers ?? null });

/**
 * `signature` names one, `no_signature` asks for none, and neither is the account's default;
 * `as_attachment` carries the message as its `.eml` instead of its parts (`mp draft forward --as-attachment`).
 * A server-only hit is forwarded by the daemon from the server's copy, ingesting nothing (PERSO-155).
 */
export const draftForward = (
  account: string,
  source: MessageSource,
  headers?: DraftHeaders,
  opts: { signature?: string; no_signature?: boolean; as_attachment?: boolean } = {},
): Promise<DraftCreated> =>
  invoke<DraftCreated>("draft_forward", {
    account,
    source,
    as_attachment: opts.as_attachment ?? null,
    headers: headers ?? null,
    signature: opts.signature ?? null,
    no_signature: opts.no_signature ?? null,
  });

/** A reply or reply-all to a server-only search hit, built from the hit itself. */
export const draftFromMessage = (account: string, kind: DraftKind, message: DraftMessage): Promise<DraftCreated> =>
  invoke<DraftCreated>("draft_from_message", { account, kind, message });

export const draftPath = (account: string, id: string): Promise<DraftLocation> =>
  invoke<DraftLocation>("draft_path", { account, id });

export const draftApprove = (account: string, ids: string[]): Promise<DraftStatusBatch> =>
  invoke<DraftStatusBatch>("draft_approve", { account, ids });

export const draftDemote = (account: string, ids: string[]): Promise<DraftStatusBatch> =>
  invoke<DraftStatusBatch>("draft_demote", { account, ids });

export const draftValidate = (account: string, id: string): Promise<DraftValidation> =>
  invoke<DraftValidation>("draft_validate", { account, id });

export const draftPreview = (account: string, id: string): Promise<DraftPreview> =>
  invoke<DraftPreview>("draft_preview", { account, id });

/** Rewrites the recipient lines; `subject` absent keeps the draft's own. */
export const draftSetRecipients = (
  account: string,
  id: string,
  fields: { to: string; cc: string; bcc: string; subject?: string },
): Promise<DraftLocation> =>
  invoke<DraftLocation>("draft_set_recipients", {
    account,
    id,
    to: fields.to,
    cc: fields.cc,
    bcc: fields.bcc,
    subject: fields.subject ?? null,
  });

/**
 * Settle a drafts-mirror conflict for one side (PERSO-395): `id` is the
 * conflict copy, or a draft with exactly one; a draft with none is refused.
 */
export const draftResolve = (account: string, id: string, keep: "local" | "server"): Promise<DraftResolved> =>
  invoke<DraftResolved>("draft_resolve", { account, id, keep });

export const signatureList = (account: string): Promise<SignatureListing> =>
  invoke<SignatureListing>("signature_list", { account });

/** A signature's file and content; a name that names nothing is `not_found`. */
export const signatureRead = (name: string): Promise<SignatureFile> => invoke<SignatureFile>("signature_read", { name });

/** A new, empty signature, refused for a name already taken; the editor opens its `path` next. */
export const signatureCreate = (name: string): Promise<SignatureFile> => invoke<SignatureFile>("signature_create", { name });

/** Renames a signature, carrying every default that named it; answers `account`'s listing. */
export const signatureRename = (account: string, old: string, name: string): Promise<SignatureListing> =>
  invoke<SignatureListing>("signature_rename", { account, old, new: name });

/** Deletes a signature, clearing every default that named it; answers `account`'s listing. */
export const signatureDelete = (account: string, name: string): Promise<SignatureListing> =>
  invoke<SignatureListing>("signature_delete", { account, name });

/** Makes `name` the account's default, or clears it with null; answers `account`'s listing. */
export const signatureSetDefault = (account: string, name: string | null): Promise<SignatureListing> =>
  invoke<SignatureListing>("signature_set_default", { account, name });

/**
 * Blocks a full address or `@domain` for every account (PERSO-261), moving
 * the mail already in each Inbox to its Junk folder; a refused entry is a
 * `protocol` error with the daemon's sentence.
 */
export const senderBlock = (address: string): Promise<SenderBlocked> => invoke<SenderBlocked>("sender_block", { address });

/** Removes an entry from the blocked senders; nothing moves back. */
export const senderUnblock = (address: string): Promise<SenderUnblocked> => invoke<SenderUnblocked>("sender_unblock", { address });

/** The blocked senders, lowercase and sorted. */
export const senderList = (): Promise<BlockedSenders> => invoke<BlockedSenders>("sender_list");

// The notes on mail (docs/rust-layer.md, "Notes on mail", PERSO-315): one
// `note.*` call each. Every write publishes `note.changed` with the whole list.

/** The presets the note prompt offers, in its order. */
export const notePresets = (): Promise<NotePresets> => invoke<NotePresets>("note_presets");

/** Every note, newest first. */
export const noteList = (): Promise<NoteListing> => invoke<NoteListing>("note_list");

/** The note on the message or draft `selector` names; any copy's selector names a message's. */
export const noteGet = (selector: string): Promise<NoteLookup> => invoke<NoteLookup>("note_get", { selector });

/**
 * Add a note on a selector, edit one by id (what the request leaves out is
 * kept), or with neither add a note asking for a new email from `account`;
 * a refusal is a `protocol` error with the daemon's sentence.
 */
export const noteSet = (params: NoteSetParams): Promise<Note> => invoke<Note>("note_set", { params });

/** The same note on each of `params.selectors`; answers the notes it set. */
export const noteSetMany = (params: NoteSetManyParams): Promise<NoteListing> => invoke<NoteListing>("note_set_many", { params });

/** Remove one note by its id. */
export const noteClear = (id: string): Promise<NoteCleared> => invoke<NoteCleared>("note_clear", { id });

/** Remove every done note. */
export const noteClearDone = (): Promise<NoteCleared> => invoke<NoteCleared>("note_clear_done");

/** The batch prompt for `ids`, or for every open note; changes nothing. */
export const noteExport = (ids?: string[]): Promise<NoteExport> => invoke<NoteExport>("note_export", { ids: ids ?? null });

/** The batch prompt for `ids`, marking the open notes among them handed off. */
export const noteHandoff = (ids?: string[]): Promise<NoteExport> => invoke<NoteExport>("note_handoff", { ids: ids ?? null });

/** The agent `[agent]` of config.toml names, and where the desktop opens it; a bad `default` is `setup`. */
export const agentSettings = (): Promise<AgentSettings> => invoke<AgentSettings>("agent_settings");

/**
 * Send the batch prompt `text` to the agent through hc, as the TUI's `x`
 * does (PERSO-428): into the running agent, or a new one in a tab of the
 * Herdr app, else in the background; `date` is today, `YYYY-MM-DD`.
 * `not_routable` (no hc, or not pi) starts nothing; a refusal is `setup`.
 */
export const agentSend = (text: string, date: string): Promise<AgentSendOutcome> => invoke<AgentSendOutcome>("agent_send", { text, date });

/**
 * Start the agent with a detached `paseo run` on the batch prompt `text`;
 * `date` is today, `YYYY-MM-DD`. Answers what paseo printed.
 */
export const agentPaseo = (text: string, date: string): Promise<string> => invoke<string>("agent_paseo", { text, date });

/** Opens the file in the resolved editor and never waits for it; a launch failure is `setup`. */
export const editorOpen = (path: string): Promise<EditorLaunch> => invoke<EditorLaunch>("editor_open", { path });

/**
 * Opens the daemon's config.toml (`config.get`'s path) in the resolved editor;
 * `not_found` when the daemon has no configuration yet.
 */
export const configOpen = (): Promise<EditorLaunch> => invoke<EditorLaunch>("config_open");

/** Opens the daemon's log file (`diagnostic.log_path`) in the resolved editor; `not_found` when it does not exist yet. */
export const logOpen = (): Promise<EditorLaunch> => invoke<EditorLaunch>("log_open");

/**
 * Writes a received message's Markdown rendition (`message.materialise_markdown`,
 * mode 0444) and answers its file, which the embedded route's `terminal_spawn`
 * opens, the TUI's `e`; `not_found` when the store no longer holds the row. A
 * server-only hit's is the daemon's rendering of the server's copy (PERSO-155).
 */
export const messageMarkdownPath = (account: string, source: MessageSource): Promise<OpenedFile> =>
  invoke<OpenedFile>("message_markdown_path", { account, source });

/**
 * Opens a received message's Markdown rendition (`message.materialise_markdown`,
 * read-only) in the resolved external editor, the TUI's `e` on the external
 * route; `not_found` when the store no longer holds the row.
 */
export const messageMarkdownOpen = (account: string, source: MessageSource): Promise<EditorLaunch> =>
  invoke<EditorLaunch>("message_markdown_open", { account, source });

/** The daemon's configuration (`config.get`): its file, its state and the part the Settings view shows. */
export const configGet = (): Promise<ConfigSnapshot> => invoke<ConfigSnapshot>("config_get");

/** Whether each account's passwords and token are stored, never what they are (`account.credentials`). */
export const accountCredentials = (): Promise<AccountCredentials> => invoke<AccountCredentials>("account_credentials");

/**
 * Reload config.toml. A file that does not load rejects with a `protocol`
 * error of code -32007 carrying the daemon's sentence, after its
 * `config.invalid` event named the line.
 */
export const configReload = (): Promise<ConfigSwap> => invoke<ConfigSwap>("config_reload");

/**
 * The window's focus (PERSO-325): reload config.toml as `configReload` does
 * when it changed since `configOpen` read it; null, with nothing asked of the
 * daemon, when it did not change or was never opened.
 */
export const configReloadIfChanged = (): Promise<ConfigSwap | null> => invoke<ConfigSwap | null>("config_reload_if_changed");

/** Store the SMTP or IMAP password of `account` through the daemon's secrets backend. */
/** The `kind` password of `account`, or with `null` one password stored as both (PERSO-297). */
export const configSetPassword = (account: string, kind: SecretKind | null, value: string): Promise<SecretStored> =>
  invoke<SecretStored>("config_set_password", { account, kind, value });

/**
 * Append the wizard's account to config.toml (`config.add_account`). The
 * draft carries no secret; the daemon refuses a taken name, a missing
 * file (then `configInit`) and a block that does not load, each with its
 * own sentence.
 */
export const configAddAccount = (account: AccountDraft): Promise<ConfigSwap> => invoke<ConfigSwap>("config_add_account", { account });

/** Write the first config.toml, holding the wizard's account (`config.init`); refused where a file exists. */
export const configInit = (account: AccountDraft): Promise<ConfigInitialised> => invoke<ConfigInitialised>("config_init", { account });

/**
 * Start the device-code sign-in of a `graph` account, awaited
 * as `oauth2_login`: its one `operation.progress` (phase `device_code`)
 * carries "<url> <code>", and it settles with an `OAuth2Stored`. With a
 * `candidate` (the wizard's draft, named `account`) the account need not be
 * configured: the daemon stages the token until the write promotes it.
 */
export const configOauth2Login = (account: string, candidate?: AccountDraft): Promise<OperationStarted> =>
  invoke<OperationStarted>("config_oauth2_login", candidate ? { account, candidate } : { account });

/**
 * Test the wizard's candidate before anything is written (`config.probe`):
 * a login, or the server's mailbox list. A server that refuses answers
 * `ok: false` with its sentence; the daemon's refusals of the call (a
 * candidate named like a configured account with no staged sign-in) reject.
 * `password` is a password account's, held by the wizard until the write.
 */
export const configProbe = (account: AccountDraft, check: ProbeCheck, password?: string): Promise<ProbeAnswer> =>
  invoke<ProbeAnswer>("config_probe", password === undefined ? { account, check } : { account, check, password });


export const editorSettingGet = (): Promise<EditorSetting> => invoke<EditorSetting>("editor_setting_get");

/** `null` clears the setting. */
export const editorSettingSet = (editor: string | null): Promise<EditorSetting> =>
  invoke<EditorSetting>("editor_setting_set", { editor });

/** One key of `desktop.json`, `null` when unset; an unknown key rejects with `not_found`. */
export const settingGet = (key: SettingKey): Promise<string | null> => invoke<string | null>("setting_get", { key });

/** Set one key of `desktop.json`, or remove it with `null`; answers the value it holds afterwards. */
export const settingSet = (key: SettingKey, value: string | null): Promise<string | null> =>
  invoke<string | null>("setting_set", { key, value });

export const sendHoldStatus = (account?: string): Promise<HoldListing> =>
  invoke<HoldListing>("send_hold_status", { account: account ?? null });

export const sendCancelHold = (operation_id: string): Promise<HoldCancelled> =>
  invoke<HoldCancelled>("send_cancel_hold", { operation_id });

/**
 * Send one draft; a `draft` status is validated and approved first. Rejects
 * with a `SendRefusal`: a GuiError, with `invalid` for a file that does not parse.
 */
export const sendDraft = (account: string, id: string, hold: boolean): Promise<SendStarted> =>
  invoke<SendStarted>("send_draft", { account, id, hold });

/** Send every approved draft of `account`, one operation. */
export const sendApproved = (account: string, hold: boolean): Promise<SendStarted> =>
  invoke<SendStarted>("send_approved", { account, hold });

// The outbox (docs/rust-layer.md, "The outbox"): the listing, a retry the
// Rust layer awaits as `outbox_retry`, and a discard that answers at once.

export const outboxList = (account: string): Promise<OutboxListing> =>
  invoke<OutboxListing>("outbox_list", { account });

/** Rejects with `-32602` for a row the daemon will not retry; the end arrives as `outbox_retry`. */
export const outboxRetry = (account: string, row_id: number): Promise<OperationStarted> =>
  invoke<OperationStarted>("outbox_retry", { account, row_id });

export const outboxDiscard = (account: string, row_id: number): Promise<OutboxDiscarded> =>
  invoke<OutboxDiscarded>("outbox_discard", { account, row_id });

// The calendar (docs/rust-layer.md, "The calendar").

/** The calendars of every account, or of `account`, with their visibility. */
export const calendarList = (account?: string): Promise<CalendarInfo[]> =>
  invoke<CalendarInfo[]>("calendar_list", { account: account ?? null });

/** Show or hide one calendar; the daemon's `calendar.changed` reads the view again. */
export const calendarSetVisibility = (account: string, calendar: string, visible: boolean): Promise<void> =>
  invoke<void>("calendar_set_visibility", { account, calendar, visible });

/** The events of the visible calendars from `start` to `end` (RFC 3339 with an offset, `end` exclusive), every account merged. */
export const calendarView = (start: string, end: string, zone: string | null): Promise<CalendarViewResult> =>
  invoke<CalendarViewResult>("calendar_view", { start, end, zone });

// The calendar reminders (docs/rust-layer.md, "The reminders").

/** The reminders that fired and wait, every account's. */
export const calendarReminders = (): Promise<CalendarReminder[]> => invoke<CalendarReminder[]>("calendar_reminders");

/** Dismiss a reminder; the daemon's `calendar.reminders_changed` reads the banner again in every window. */
export const reminderDismiss = (account: string, event: string): Promise<void> =>
  invoke<void>("reminder_dismiss", { account, event });

/** Snooze a reminder for `minutes`. */
export const reminderSnooze = (account: string, event: string, minutes: number): Promise<void> =>
  invoke<void>("reminder_snooze", { account, event, minutes });

/** Raise the system notification of a made-up reminder, to check that the system shows them. */
export const reminderNotifyTest = (): Promise<void> => invoke<void>("reminder_notify_test");

/** Open an invitation mail's `invite.ics` in the editor; `not_found` when the row has none. */
export const inviteSourceOpen = (account: string, row_id: number): Promise<EditorLaunch> =>
  invoke<EditorLaunch>("invite_source_open", { account, row_id });

// The invitations (docs/rust-layer.md, "The calendar"): a message's event,
// an answer the Rust layer awaits as `rsvp`, and the Graph probe of the
// New invitation form.

/** The event a message carries and its server event, or null for one with no invitation. */
export const inviteGet = (account: string, row_id: number): Promise<InviteCard | null> =>
  invoke<InviteCard | null>("invite_get", { account, row_id });

/**
 * Create an event (`event.create`, PERSO-255); the end arrives as
 * `event_create`, its result an `EventWriteResult`. The start answers the
 * transaction id a retry of the same form sends again. A refusal's message
 * is the daemon's sentence.
 */
export const eventCreate = (params: EventCreateParams): Promise<EventCreateStarted> =>
  invoke<EventCreateStarted>("event_create", { params });

/**
 * The free/busy of the people and rooms `params` names and of the account
 * (`calendar.freebusy`, CAL-14), once it settled: the account's schedule
 * first, an address the server cannot read carrying its `error`. A
 * refusal's message is the daemon's sentence.
 */
export const calendarFreeBusy = (params: CalendarFreeBusyParams): Promise<CalendarFreeBusyResult> =>
  invoke<CalendarFreeBusyResult>("calendar_freebusy", { params });


/**
 * Change the fields `params` names on an event (`event.update`, PERSO-255);
 * the end arrives as `event_change`, its result an `EventUpdateResult`. A
 * refusal's message is the daemon's sentence.
 */
export const eventUpdate = (params: EventUpdateParams): Promise<OperationStarted> =>
  invoke<OperationStarted>("event_update", { params });

/**
 * Cancel a meeting the user organizes, telling its attendees
 * (`event.cancel`); `scope` names an occurrence alone or its whole series.
 * The end arrives as `event_change`.
 */
export const eventCancel = (account: string, event: string, comment: string | null, scope: "occurrence" | "series" | null = null): Promise<OperationStarted> =>
  invoke<OperationStarted>("event_cancel", scope ? { account, event, comment, scope } : { account, event, comment });

/** Delete an event that tells nobody (`event.delete`), an occurrence alone or its whole series in `scope`; the end arrives as `event_change`. */
export const eventDelete = (account: string, event: string, scope: "occurrence" | "series" | null = null): Promise<OperationStarted> =>
  invoke<OperationStarted>("event_delete", scope ? { account, event, scope } : { account, event });

/** One event, or a series master, with the series of an occurrence (`event.get`), which the whole series' form reads. */
export const eventGet = (account: string, event: string): Promise<EventGetResult> => invoke<EventGetResult>("event_get", { account, event });

/**
 * Answer an event; the end arrives as `rsvp`, its result an
 * `EventRespondResult`. `send_response` is null on an invitation mail's
 * event, whose answer is the reply mail itself; `proposed_time` is the new
 * time a tentative or a decline proposes, null for none.
 */
export const eventRespond = (
  account: string,
  event: string,
  response: "accept" | "tentative" | "decline",
  comment: string | null,
  send_response: boolean | null,
  proposed_time: EventProposedTime | null = null,
): Promise<OperationStarted> => invoke<OperationStarted>("event_respond", { account, event, response, comment, send_response, proposed_time });

/** The daemon's Graph sentence for a Graph account, null for one that can send invitations. */
export const inviteRefusal = (account: string): Promise<InviteRefusal> =>
  invoke<InviteRefusal>("invite_refusal", { account });

/** The New invitation form's fields; an empty one is not sent, and `end` and `duration` are exclusive. */
export type InviteFields = {
  subject: string;
  start: string;
  to?: string | null;
  cc?: string | null;
  end?: string | null;
  duration?: string | null;
  location?: string | null;
  description?: string | null;
};

/** Send a new invitation; the end arrives as `send_invite`, its result a `SendOutcome`. A refusal's message is the daemon's sentence. */
export const sendInvite = (account: string, fields: InviteFields): Promise<OperationStarted> =>
  invoke<OperationStarted>("send_invite", { account, ...fields });

// The contacts (docs/rust-layer.md, "The contacts").

/** `account`'s contacts matching `query` (all of them for an empty one), at most `limit`, best first. */
export const contactSearch = (account: string, query: string, limit: number): Promise<ContactSearch> =>
  invoke<ContactSearch>("contact_search", { account, query, limit });

/** Rebuild `account`'s contact index; the end arrives as `contact_rebuild`, its result a `ContactRebuilt`. */
export const contactRebuild = (account: string): Promise<OperationStarted> =>
  invoke<OperationStarted>("contact_rebuild", { account });

/** A new draft named `name` to the contact, its vCard written beside the drafts and attached. */
export const contactVcardDraft = (account: string, name: string, address: string, display_name: string): Promise<VcardDraft> =>
  invoke<VcardDraft>("contact_vcard_draft", { account, name, address, display_name });

export const syncTrigger = (account: string, mode: SyncMode): Promise<OperationStarted> =>
  invoke<OperationStarted>("sync_trigger", { account, mode });

// Attachments and the browser rendition (docs/rust-layer.md, "Attachments").

// A `source` is a stored row or a server-only hit, whose parts and `.eml` the
// daemon reads from the server's copy without ingesting it (PERSO-155).

/** A message's parts (`message.attachments`, PERSO-222): in reading order, each with the `part` that addresses it. */
export const messageAttachments = (account: string, source: MessageSource): Promise<MessageAttachment[]> =>
  invoke<MessageAttachment[]>("message_attachments", { account, source });

/** Open part `part` of a message with the system opener. */
export const attachmentOpen = (account: string, source: MessageSource, part: number): Promise<OpenedFile> =>
  invoke<OpenedFile>("attachment_open", { account, source, part });

/** Copy `parts` into `dest_dir` (absolute or `~`), with the `_1` rule for a name already taken. */
export const attachmentSave = (account: string, source: MessageSource, parts: number[], dest_dir: string): Promise<SavedAttachments> =>
  invoke<SavedAttachments>("attachment_save", { account, source, parts, dest_dir });

/** Copy the message's own `<date>_<subject>.eml` into `dest_dir` (absolute or `~`), as `mp mail export` does. */
export const messageExport = (account: string, source: MessageSource, dest_dir: string): Promise<ExportedMessage> =>
  invoke<ExportedMessage>("message_export", { account, source, dest_dir });

/** The daemon's browser rendition, opened; null for a message with no HTML part. */
export const htmlOpen = (account: string, row_id: number): Promise<OpenedFile | null> =>
  invoke<OpenedFile | null>("html_open", { account, row_id });

/** A server-only hit's markup, written into the app cache and opened in the browser. */
export const hitHtmlOpen = (html: string): Promise<OpenedFile> => invoke<OpenedFile>("hit_html_open", { html });

/** A draft as its send would build it (`draft.html`), written into the app cache and opened in the browser. */
export const draftHtmlOpen = (account: string, id: string): Promise<OpenedFile> =>
  invoke<OpenedFile>("draft_html_open", { account, id });

export const draftAttachments = (account: string, id: string): Promise<DraftAttachments> =>
  invoke<DraftAttachments>("draft_attachments", { account, id });

/** Append an absolute or `~` path to the draft's `attachments:`; a missing file or a duplicate is refused. */
export const draftAttach = (account: string, id: string, path: string): Promise<DraftAttachments> =>
  invoke<DraftAttachments>("draft_attach", { account, id, path });

export const draftAttachmentRemove = (account: string, id: string, index: number): Promise<DraftAttachments> =>
  invoke<DraftAttachments>("draft_attachment_remove", { account, id, index });

/** `file`: for a folder entry, the position of one of the files `draft_attachments` lists inside it (PERSO-215). */
export const draftAttachmentOpen = (account: string, id: string, index: number, file?: number): Promise<OpenedFile> =>
  invoke<OpenedFile>("draft_attachment_open", file === undefined ? { account, id, index } : { account, id, index, file });

/** Fetch a server-only message into the store; answers once the fetch has ended. */
export const messageFetch = (account: string, mailbox: string, message_id: string): Promise<FetchOutcome> =>
  invoke<FetchOutcome>("message_fetch", { account, mailbox, message_id });

export const restartDaemon = (): Promise<void> => invoke<void>("restart_daemon");

export const interceptedUrls = (): Promise<InterceptedUrl[]> =>
  invoke<InterceptedUrl[]>("intercepted_urls");

export const openExternal = (url: string): Promise<void> => invoke<void>("open_external", { url });

export const versionInfo = (): Promise<VersionInfo> => invoke<VersionInfo>("version_info");

// The app's own update (docs/rust-layer.md, "Updates"). Unlike the other
// commands, `update_skip`, `update_install` and `update_restart` reject with a
// plain string, the sentence to show (`updateReason` in src/app/updates.ts).

/** Check for a newer app; never rejects, a failure is the answer's `failed` state. */
export const updateCheck = (manual: boolean): Promise<UpdateCheck> => invoke<UpdateCheck>("update_check", { manual });

/** What this run knows (the running version, the held or installed update, the last check), never from the network. */
export const updateStatus = (): Promise<UpdateStatus> => invoke<UpdateStatus>("update_status");

/** Record `version` as skipped: the silent check no longer announces it. */
export const updateSkip = (version: string): Promise<null> => invoke<null>("update_skip", { version });

/** Download, verify and install the held update; `finished` on the channel once the new bundle is in place. */
export const updateInstall = (on_progress: Channel<UpdateProgress>): Promise<null> =>
  invoke<null>("update_install", { on_progress });

/** Stop the daemon and relaunch into the installed update; the frontend asks about open drafts first. */
export const updateRestart = (): Promise<null> => invoke<null>("update_restart");

export const fixtureSimulate = (what: FixtureSimulation): Promise<void> =>
  invoke<void>("fixture_simulate", { what });
