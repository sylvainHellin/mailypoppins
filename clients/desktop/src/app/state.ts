// The desktop shell's model: connection, bootstrap, the fetched lists, the
// selection and the presentation state. Pure; the reducer is in reducer.ts.

import type { Theme } from "@/app/theme";
import type { Dismissal } from "@/app/health";
import type { ReaderMode } from "@/app/readerMode";
import type { TerminalFontSetting } from "@/lib/terminal-font";
import type { Action } from "@/app/reducer";
import type { CalendarLoad } from "@/app/calendar";
import { emptyReaderCache, type ReaderCache } from "@/app/readerCache";
import type { RepeatFields } from "@/app/recurrence";
import type { ConversationPatch, ListPatch } from "@/protocol/generated";
import type {
  AccountCredentials,
  Bootstrap,
  CalendarEvent,
  CalendarInfo,
  CalendarReminder,
  ConfigInvalid,
  ConversationRow,
  DraftEntry,
  DraftMessage,
  HealthCheck,
  HoldStatus,
  MessageFlags,
  MessageListRow,
  Note,
  NotePreset,
  OutboxListing,
  Progress,
  SearchOrder,
  ThreadListing,
  ThreadMessage,
} from "@/protocol/types";
import type {
  AccountInfo,
  ConfigSnapshot,
  ConnectionStatus,
  ContactSearch,
  GuiError,
  InterceptedUrl,
  InviteCard,
  MailboxListing,
  MessageList,
  MessageMeta,
  MessageSource,
  SearchForm,
  SecretKind,
  SignatureListing,
  SyncMode,
  VersionInfo,
} from "@/lib/gui-types";

export type Pane = "sidebar" | "list" | "reader";
export const PANES: readonly Pane[] = ["sidebar", "list", "reader"];

/**
 * What the window shows beside the sidebar: the mail panes (list and reader,
 * or the outbox view in the list pane), or one full-pane view. A full-pane
 * view is the `list` pane for focus; it has no reader.
 */
export type View = "mail" | "contacts" | "calendar" | "settings";
export const VIEWS: readonly View[] = ["mail", "contacts", "calendar", "settings"];

export type Layout = "wide" | "medium" | "narrow";

/**
 * A refused config.toml: the file, the line and why, as `config.invalid`
 * carries them. `atStartup` says the daemon started on a file that did not
 * load (`config.get`'s state `invalid`), so it serves no configuration;
 * without it the daemon kept the one it had. The startup state has no
 * reason of its own, so its `message` is empty until a `config.invalid`
 * gives one.
 */
export type ConfigProblem = ConfigInvalid & { atStartup: boolean };

/**
 * A fetched answer. `gen` moves every time the answer goes stale, even when
 * it already is, and `loadedGen` is the generation the data (or the error)
 * was fetched at; the answer is stale while they differ. An event arriving
 * during a fetch moves `gen` past the one the fetch was asked at, so its
 * answer lands stale and the loader fetches again.
 */
export type Loadable<T> = {
  data: T | null;
  gen: number;
  loadedGen: number;
  error: GuiError | null;
};

export function emptyLoadable<T>(): Loadable<T> {
  return { data: null, gen: 1, loadedGen: 0, error: null };
}

export function isStale<T>(l: Loadable<T>): boolean {
  return l.gen !== l.loadedGen;
}

/**
 * A new generation, also for an answer already stale: a fetch under way was
 * asked before the change, so its answer must not settle the new one.
 */
export function markStale<T>(l: Loadable<T>): Loadable<T> {
  return { ...l, gen: l.gen + 1 };
}

/** The daemon's `account_not_ready`: the account cannot serve its store yet, or has none. */
export const ACCOUNT_NOT_READY = -32006;

/**
 * Whether `error` is the daemon refusing `account` because it is still
 * opening the account's store (PERSO-109): `account_not_ready` while the
 * account's runtime is `opening`. Not a failure to show: the daemon answers
 * before it has opened the stores, and the account's `ready` event reads the
 * refused list again, so a pane shows the account opening meanwhile.
 */
export function refusedWhileOpening(s: AppState, account: string | null, error: GuiError | null): boolean {
  if (!account || !error || !("code" in error) || error.code !== ACCOUNT_NOT_READY) return false;
  const info = s.accounts.data?.find((a) => a.name === account);
  const state = info?.runtime_state ?? s.bootstrap?.snapshot.accounts.find((a) => a.name === account)?.state;
  return state === "opening";
}

/**
 * The selected message, by its stable identifiers. `row_id` is per store and
 * per daemon instance, so after a re-bootstrap it is not trusted
 * (`verified: false`) until the reloaded list confirms it by `message_id`.
 */
export type MessageRef = {
  row_id: number;
  message_id: string;
  selector: string;
  verified: boolean;
};

export type Selection = {
  account: string | null;
  mailbox: string | null;
  message: MessageRef | null;
  /** A draft id when the Drafts mailbox is selected, or a conversation's draft member is. */
  draft: string | null;
  /** The key of a server-only search hit under the cursor, which has no row to open. */
  hit: string | null;
  /**
   * In a conversation list (ticket 0142), the row under the cursor: a header by its
   * `thread_id`, with `message` its `latest`, or one of its expanded members
   * by `memberKey`, with `message` (or `draft`) that member. Absent or null
   * everywhere else; a list of messages ignores it.
   */
  conversation?: ConversationCursor | null;
};

/**
 * Where the cursor is in a conversation list: on the header of `thread_id`
 * (`member` null) or on one of its expanded members, `row:<id>` for a message
 * and `draft:<id>` for a draft (`memberKey`).
 */
export type ConversationCursor = { thread_id: string; member: string | null };

/** A member's key in a `ConversationCursor`: its row id, or its draft id. */
export function memberKey(m: ThreadMessage): string {
  return m.draft_id ? `draft:${m.draft_id}` : `row:${m.id}`;
}

/**
 * The members under one expanded conversation row, oldest first: the
 * `message_thread` of `row_id` (its `latest`), which every reload of the list
 * reads again, since a delta about any mailbox can change them.
 */
export type Expansion = Loadable<ThreadListing> & { row_id: number };

export type Prefs = {
  sidebarCollapsed: boolean;
  /** The list pane's width in px, wide and medium layouts. */
  listWidth: number;
  /** `!`: the activity area hides its notices; a live hold card still shows. */
  activityHidden: boolean;
  /**
   * The accounts listed one row per message (ticket 0142): every other
   * account lists one row per conversation, so a new account starts grouped.
   * `tc`, its palette entry and the Settings switch add and remove an account.
   */
  flatListAccounts: string[];
  /**
   * The actions last run from the palette, most recent first, at most
   * {@link PALETTE_RECENT_MAX}: a search's equal matches list in this order.
   */
  paletteRecent: string[];
  /**
   * The last bootstrap served at least one account: the next start draws
   * the shell as soon as the daemon is connected, before its bootstrap
   * arrives, where a first run keeps the connecting screen until it knows
   * whether to show the setup screen ({@link screenFor}).
   */
  hadAccounts: boolean;
};

export const PALETTE_RECENT_MAX = 30;

export const DEFAULT_PREFS: Prefs = {
  sidebarCollapsed: false,
  listWidth: 420,
  activityHidden: false,
  flatListAccounts: [],
  paletteRecent: [],
  hadAccounts: false,
};
export const LIST_WIDTH_MIN = 260;
export const LIST_WIDTH_MAX = 720;
/** The reader keeps at least this much of the pane row, whatever the list width. */
export const READER_MIN = 320;
/** What "Widen list" and "Narrow list" move the splitter by. */
export const LIST_WIDTH_STEP = 40;

/**
 * `mutation` is the confirmation or the move picker `dialog` describes;
 * `compose` is the wizard or the recipients dialog `composeDialog` describes;
 * `attachments` is the open, save or attach dialog `attachDialog` describes;
 * `rsvp` is the reply choice `rsvpDialog` describes; `invite` is the New
 * invitation form `inviteDialog` describes; `event` is the event form
 * `eventDialog` describes; `event_remove` is the cancel or delete
 * confirmation `eventRemoveDialog` describes; `event_scope` is the choice
 * between an occurrence and its whole series `eventScopeDialog` describes;
 * `signatures` is the Signatures
 * dialog `signaturesDialog` describes; `block_sender` is the chooser
 * `blockDialog` describes; `blocked_senders` is the Blocked senders dialog,
 * which reads `blockedSenders`; `activity` is the activity log;
 * `password` is the password dialog `passwordDialog` describes;
 * `account_wizard` is the account wizard `accountWizard` describes;
 * `device_code` is the sign-in `signIn` describes; `compose_leave` is the
 * question `composeLeave` describes; `server_search` is the Server Search
 * form `serverSearchDialog` describes; `note_prompt` is the note prompt
 * `notePrompt` describes; `notes` is the notes list, which reads `notes`.
 */
export type Overlay =
  | "palette"
  | "help"
  | "restart"
  | "intercepted"
  | "mutation"
  | "compose"
  | "attachments"
  | "rsvp"
  | "invite"
  | "event"
  | "signatures"
  | "block_sender"
  | "blocked_senders"
  | "activity"
  | "password"
  | "account_wizard"
  | "device_code"
  | "compose_leave"
  | "server_search"
  | "account_picker"
  | "folder_picker"
  | "event_remove"
  | "event_scope"
  | "note_prompt"
  | "notes"
  | null;

/**
 * The reader's headers. The body is the `mpmsg` document the iframe loads
 * itself, or in text mode the plain text `ReaderText` reads and caches
 * (src/app/readerMode.ts), so the model holds no body.
 */
export type ReaderState = {
  key: string | null;
  meta: MessageMeta | null;
  load: Loadable<true>;
};

export function emptyReader(): ReaderState {
  return { key: null, meta: null, load: emptyLoadable() };
}

/** One search result, local or from the server, in the list's shape. */
export type SearchHit = {
  /** Unique within one search: the mailbox and the message_id, or the hit's position when it has none. */
  key: string;
  account: string;
  /** The mailbox slug (local) or sidebar label (server) it was found under. */
  mailbox: string;
  /** Null for a server hit whose server returned no `Message-ID:`, which can be listed and not opened. */
  message_id: string | null;
  /** Null for a server-only hit the store has never ingested. */
  row_id: number | null;
  /**
   * A local hit's uid in `mailbox`, which a `state.remove` of its message names
   * it by (PERSO-286); null for a server hit, whose wire carries no uid.
   */
  uid: number | null;
  selector: string | null;
  from: string;
  subject: string;
  date_display: string;
  date_sort: string;
  flags: MessageFlags;
  has_attachments: boolean;
  is_invite: boolean;
  origin: "local" | "server";
  /**
   * A server hit's place in its search's stream, which the settle's
   * `hit_order` lists (PERSO-273); null for a local hit, and for a server
   * hit of a daemon that numbers none.
   */
  seq: number | null;
  /**
   * A server hit's headers and bodies under the hit's own names, what
   * `draft_from_message` builds a reply or a forward from; null for a local hit.
   */
  source: DraftMessage | null;
};

/** What the event stream says about a server search, by operation id. */
export type SearchSignal =
  | { kind: "hit"; operation_id: string; hit: SearchHit }
  | { kind: "finish"; operation_id: string; state: string; result: unknown; error: string | null }
  | { kind: "dropped"; operation_id: string; reason: string };

/**
 * `searching`: the local query or the server start is in flight;
 * `running`: the server operation streams hits; the rest are terminal.
 */
export type SearchStatus = "searching" | "running" | "done" | "cancelled" | "failed" | "dropped";

/** The Server Search form's scope toggle, the TUI's "Search In" (#0086b). */
export type SearchScope = "mailbox" | "account";

/** What the Server Search form held: its fields and its scope. */
export type SearchFormState = { fields: SearchForm; scope: SearchScope };

/**
 * The Server Search form (`ff`, PERSO-115): the account it searches, the
 * selected mailbox under the name both search methods take (its sidebar
 * label; null when no mailbox is selected or it is Drafts, which has no
 * server folder), and what the form opens with.
 */
export type ServerSearchDialog = { account: string; mailbox: string | null; form: SearchFormState };

export type SearchState = {
  query: string;
  account: string;
  mode: "local" | "server";
  hits: SearchHit[];
  /** The server operation, once `search_server_start` answered. */
  operationId: string | null;
  status: SearchStatus;
  /** Moves with every run, so a late answer to an older run is dropped. */
  seq: number;
  error: string | null;
  /**
   * The settled summary: hits the server counted, mailboxes it could not
   * reach, the terms the local store answered rather than the server
   * (`local_terms` of a `coverage: "local"` settle, PERSO-131), empty when the
   * server answered every term, why the local store searched a mailbox the
   * server could not search (the distinct reasons of `local_mailboxes`,
   * PERSO-214), and whether the limit cut the answer (`truncated`) or
   * Microsoft Graph's 1000-result cap did (`capped`, PERSO-175).
   */
  summary: {
    hits: number;
    unreachable: number;
    localTerms: string[];
    localReasons: string[];
    truncated: boolean;
    capped: boolean;
  } | null;
  /**
   * Server signals that arrived before `search_server_start` answered with
   * their id; the Rust layer registers the id before it answers, so its
   * first hits can overtake the answer on the way to the webview.
   */
  early: SearchSignal[];
  /** The mailbox list's selection and focus, restored when the search ends. */
  restore: { selection: Selection; focus: Pane };
  /** The one mailbox searched (a sidebar label or the query's `in:`), or null for the whole account. */
  mailbox: string | null;
  /** A local pass the server leg follows once it ends, as the TUI's overlay runs both. */
  chain: boolean;
  /** The Server Search form this search came from, which `ff` opens with again; null for the list header's field. */
  form: SearchFormState | null;
  /** The order both passes ask for (PERSO-273), the app's `searchOrder` when the run started. */
  order: SearchOrder;
  /**
   * The order the daemon echoed for each pass that listed hits, null for a
   * pass that listed none or has not answered: what the results header names,
   * rather than what was asked for, since a daemon from before PERSO-273
   * ranks whatever it is asked (`relevance`), and a server, which gives no
   * score, answers `relevance` newest first.
   */
  echoed: { local: SearchOrder | null; server: SearchOrder | null };
};

/**
 * What a mutation does to a row: leave the list, change a flag in place, or
 * change a draft's status in place (approve, demote).
 */
export type MutationKind = "archive" | "delete" | "move" | "flag" | "read" | "discard" | "approve" | "demote";

/** A message row or a local draft a mutation names. */
export type Target = { account: string; row_id: number } | { account: string; draft: string };

/** A message row a mutation names. */
export type MessageTarget = { account: string; row_id: number };

/**
 * The key a row goes by in `pending` and `marked`: `<account>#<row_id>`, or
 * `<account>#draft:<id>` for a draft. Row ids are per daemon instance, so a
 * key does not outlive a daemon restart.
 */
export function targetKey(t: Target): string {
  return "row_id" in t ? `${t.account}#${t.row_id}` : `${t.account}#draft:${t.draft}`;
}

/** The version of a draft's file its preview keys on (`AppState.draftRevs`, PERSO-272). */
export function draftRevision(s: Pick<AppState, "draftRevs">, account: string, draft: string): string {
  return `${s.draftRevs.epoch}.${s.draftRevs.of[targetKey({ account, draft })] ?? 0}`;
}

/** The draft a `targetKey` of a draft names; null for a row's key. */
export function draftOfKey(key: string): { account: string; draft: string } | null {
  const at = key.lastIndexOf("#draft:");
  return at < 0 ? null : { account: key.slice(0, at), draft: key.slice(at + "#draft:".length) };
}

/** A count change a mutation made to one mailbox of the sidebar, to reverse on a restore. */
export type CountDelta = { account: string; mailbox: string; total: number; unread: number };

/**
 * A flag or read change of one row. `batch` is the dispatch that set it last:
 * a second change of the same axis takes it over and keeps the first one's
 * `prev`, so the restore is to what the daemon held before either.
 */
export type PendingFlag = {
  batch: number;
  /** The state the change set. */
  value: boolean | null;
  /** The state before the change, when it was known. */
  prev: boolean | null;
  counts: CountDelta[];
};

/** An archive, delete, move or discard: the row is out of its list. */
export type PendingLeave = {
  batch: number;
  kind: MutationKind;
  /** The mailbox slug an archive or a move puts the row in. */
  destination: string | null;
  /** The row as the shown list had it, and where. */
  prevRow: { key: string; row: MessageListRow; index: number } | null;
  /** The search hit as the shown search (`seq`) had it, and where. */
  prevHit: { hit: SearchHit; index: number; seq: number } | null;
  /** The draft as the shown Drafts list had it, and where. */
  prevDraft: { key: string; entry: DraftEntry; index: number } | null;
  counts: CountDelta[];
};

/** A draft's status change (approve, demote): the status set and the one before. */
export type PendingStatus = {
  batch: number;
  value: string;
  prev: string | null;
};

/**
 * One row's optimistic changes, from the moment the user acted until the
 * commands' answers confirm or refuse them. Each axis (the flag, the read
 * state, leaving the list) keeps its own saved state and the batch that owns
 * it, so the answer of one batch settles or restores its own axis only.
 */
export type PendingChange = {
  target: Target;
  /** The mailbox slug the row was in, when it was known. */
  source: string | null;
  /** The subject, for a failure notice. */
  subject: string | null;
  flag: PendingFlag | null;
  read: PendingFlag | null;
  leave: PendingLeave | null;
  /** A draft's approve or demote. */
  status: PendingStatus | null;
  /**
   * The conversation list (its list key) that showed the row as a member
   * (ticket 0142): its rows fold several messages, so a refusal reads it again
   * rather than putting a row back.
   */
  shown?: string | null;
};

/** Where a hold stands, from the `send.hold_*` event that last moved it. */
export type HoldPhase = "started" | "tick" | "cancelled" | "fired";

/**
 * How a send this window started ended, as its card or notice says it.
 * `sticky` keeps the card until it is dismissed: a failure or a partial
 * delivery of one draft, which nothing else reports.
 */
export type SendResult = { tone: "sent" | "cancelled" | "failed" | "partial"; text: string; sticky: boolean };

/**
 * A send waiting out its undo window. `remaining_secs` is always the
 * daemon's, never counted down locally. `cancelling` is set while this
 * window's `send_cancel_hold` is in flight. `outcome` is set once a send
 * this window started settles, and the card then shows it.
 */
export type HoldEntry = HoldStatus & { state: HoldPhase; cancelling: boolean; outcome?: SendResult };

/**
 * A send this window started (`x`, `cX`), from the confirm until it settles
 * or is dropped. Its drafts are "sending": not removable and not editable.
 * It lives outside `pending`, which a re-bootstrap clears, since the send's
 * operation outlives a re-bootstrap of the same daemon.
 */
export type SendRun = {
  /** The local id, until `send_draft` or `send_approved` answers with the operation. */
  token: number;
  operation_id: string | null;
  kind: "draft" | "approved";
  account: string;
  /** The draft sent, or the approved drafts the Drafts list showed at the confirm. */
  drafts: string[];
  /** The draft's subject, for a notice. */
  subject: string | null;
  /** Whether the daemon armed a hold for it, once answered. */
  held: boolean | null;
};

export type ActivityKind =
  | "applied"
  | "failed"
  | "rolled_back"
  | "hold_cancelled"
  | "hold_cancel_failed"
  | "sync_failed"
  | "compose_failed"
  | "send_failed"
  | "send_partial"
  | "rebuild_refused"
  /** An operation this window cancelled from its running card: a rebuild, an RSVP, an invitation. */
  | "operation_cancelled"
  /** A sync of this window that joined a sync already running with a smaller bound. */
  | "sync_joined";

/** How a line of the activity log reads: a failure is an error. */
export type ActivityLevel = "info" | "warning" | "error";

/**
 * One line of the activity log: a notice this window showed or a daemon
 * event it heard, stamped when it arrived (ISO 8601).
 */
export type ActivityLogEntry = { id: number; at: string; level: ActivityLevel; text: string };

/** One line of the activity area, dismissed by `id`. */
export type ActivityNotice = {
  id: number;
  kind: ActivityKind;
  account: string | null;
  text: string;
  /** The rows a failed batch put back, each with the daemon's reason. */
  rows: { key: string; label: string; reason: string }[];
};

/** The list's multi-select: row keys (`targetKey`) and the range anchor. */
export type Marked = { keys: ReadonlySet<string>; anchor: string | null };

export const NO_MARKS: Marked = { keys: new Set<string>(), anchor: null };

/**
 * A mutation that waits for the user: the confirmation archive and delete
 * ask for (the TUI's), or the mailbox picker a move opens. The targets are
 * taken when it opens, so what runs is what the dialog named.
 */
export type MutationDialog =
  | { kind: "archive" | "delete" | "approve" | "demote"; targets: Target[]; title: string; detail: string }
  /** `x`: one draft, approved first when it is not yet. */
  | { kind: "send"; targets: [{ account: string; draft: string }]; subject: string | null; title: string; detail: string }
  /** `cX`: every approved draft of `account`; `targets` are those the Drafts list shows. */
  | { kind: "send_approved"; account: string; targets: { account: string; draft: string }[]; title: string; detail: string }
  /** `sources` are the mailboxes the targets live in, which the picker leaves out; none over a search. */
  | { kind: "move"; targets: MessageTarget[]; account: string; sources: string[] }
  /**
   * An outbox row's retry or discard: both ask first, and `warning` says
   * what the row may already have done (SND-07).
   */
  | { kind: "outbox_retry"; account: string; row_id: number; title: string; detail: string; warning: string | null }
  | { kind: "outbox_discard"; account: string; row_id: number; title: string; detail: string; warning: string | null }
  /** `cL`, `cS`: a drafts-mirror conflict settled for one side; `detail` names the text that goes (PERSO-395). */
  | { kind: "resolve"; account: string; id: string; keep: "local" | "server"; title: string; detail: string };

/**
 * How an embedded editor stands: `running` from the spawn until its exit
 * frame; `exited` with a nonzero code; `crashed` when a signal ended it or
 * its status could not be read (both null); `failed` when `terminal_spawn`
 * refused, with the reason in the session's `message`. An exit with code 0
 * ends the session instead.
 */
export type EmbeddedStatus =
  | { kind: "running" }
  | { kind: "exited"; code: number }
  | { kind: "crashed"; code: number | null; signal: number | null }
  | { kind: "failed" };

/**
 * A draft open in an editor. The file's saves reach the list through the
 * watcher's `draft.changed`, whatever the route.
 *
 * `external` is the M3 route through `editor_open`: `opening` until it
 * answers, `editing` once the editor started, `error` when it did not.
 *
 * `embedded` is a terminal editor on a PTY (ticket 0130), drawn in the
 * reader area by `TerminalHost.tsx`: `session` is the PTY's id once
 * `terminal_spawn` answered, and `spawn` moves with every Reopen, which
 * mounts a fresh pane and so starts a fresh process on the same path.
 *
 * A received message's Markdown rendition (`e`, PERSO-92) opens on the
 * embedded route as a session too, with `view` naming its row or its
 * server-only hit (PERSO-155) and `draftId` its `viewId`: it is read-only, saves nothing, and its exit
 * brings the reader back to the message. On the external route it gets no
 * session, as `sc` and `sf` get none.
 */
export type ComposeSession = {
  account: string;
  draftId: string;
  path: string;
  /** The file name, what the banner calls the draft. */
  name: string;
  /** The editor command as it ran, once `editor_open` or `terminal_spawn` answered. */
  editor: string | null;
  message: string | null;
  /** The received message whose read-only rendition this is; absent for a draft. */
  view?: { source: MessageSource };
} & (
  | { kind: "external"; status: "opening" | "editing" | "error" }
  | { kind: "embedded"; session: number | null; status: EmbeddedStatus; spawn: number }
);

export type EmbeddedSession = Extract<ComposeSession, { kind: "embedded" }>;

/**
 * The session id of a received message's rendition: a slash, which no
 * draft file name holds, keeps it apart from every draft's.
 */
export function viewId(source: MessageSource): string {
  return source.kind === "row" ? `message/${source.row_id}` : `message/hit/${source.message_id}`;
}

/** An embedded session whose child still runs. */
export function isRunning(c: ComposeSession | undefined): boolean {
  return c?.kind === "embedded" && c.status.kind === "running";
}

/**
 * The question the `compose_leave` overlay asks while an embedded editor
 * runs: before a navigation away from it, which `action` replays once
 * answered, or before the window closes.
 */
export type ComposeLeave = { kind: "navigate"; action: Action } | { kind: "close" } | { kind: "restart" };

/**
 * The app's own update (ticket 0139, src/app/updates.ts): none known, one
 * available (the activity card offers Install and Later until `dismissed`),
 * one downloading with the bytes so far, one installed and waiting for a
 * restart (`asking` while the activity card offers Restart now and Later),
 * or an install that failed, which the card shows with its reason and which
 * can be retried as an available one.
 */
export type UpdateState =
  | { kind: "idle" }
  | { kind: "available"; version: string; notes?: string; date?: string; dismissed?: boolean }
  | { kind: "downloading"; version: string; downloaded: number; content_length?: number }
  | { kind: "installed"; version: string; asking: boolean }
  | { kind: "failed"; version: string; reason: string };

/**
 * What the last `update_status` or `update_check` answered about the running
 * app, for Settings; `reason` says why this build never checks, else null.
 */
export type UpdateInfo = { current: string; last_check: string | null; reason: string | null };

/**
 * The compose dialogs: the new-draft and forward wizard, and the recipients
 * edit. A new draft to a contact (the Contacts view's Enter and `n`) comes
 * with its recipient in `to`.
 */
export type ComposeDialog =
  | { kind: "new"; account: string; to?: string }
  /**
   * `as_attachment`: `cF`, the message carried as its `.eml` (PERSO-174).
   * `source` is a stored row or a server-only hit, whose recipients the
   * wizard asks for alike (PERSO-155).
   */
  | { kind: "forward"; account: string; source: MessageSource; subject: string; as_attachment: boolean }
  | { kind: "recipients"; account: string; draftId: string; to: string; cc: string; bcc: string; subject: string };

/** One attachment a dialog lists: a message's part, or a draft's entry by its index. */
/** `inline`: an image the body shows by `cid:` URL, listed after the real attachments with a tag (PERSO-165). */
/** `file`: one of the files a draft's folder entry sends, by its position in the daemon's list (PERSO-215). */
export type AttachmentItem = { part: number; name: string; size: number | null; missing: boolean; inline?: boolean; file?: number };

/** Whose attachments an open dialog lists. */
export type AttachmentOwner =
  | { kind: "message"; account: string; source: MessageSource }
  | { kind: "draft"; account: string; draftId: string };

/**
 * The attachment dialogs: pick which attachment to open (the TUI's `to`
 * picker), which parts to save and where (`ts`), or the path to attach to a
 * draft (`ta`), a text field until the native file picker is installed.
 */
export type AttachmentDialog =
  | { kind: "open"; owner: AttachmentOwner; subject: string; items: AttachmentItem[] }
  | { kind: "save"; account: string; source: MessageSource; subject: string; items: AttachmentItem[] }
  /** `te`: the message itself as `<date>_<subject>.eml`, into a directory (PERSO-174). */
  | { kind: "export"; account: string; source: MessageSource; subject: string }
  | { kind: "attach"; account: string; draftId: string; subject: string };

/** The Save dialog's directory until one is used: `attachments.rs`'s `DEFAULT_SAVE_DIR`. */
export const DEFAULT_SAVE_DIR = "~/Downloads";

/** The outbox view, which replaces the list pane's content: its account and the row under its cursor. */
export type OutboxView = { account: string; cursor: number | null };

/**
 * An outbox row action this window started: a retry until its operation
 * ends (`operation_id` null until `outbox_retry` answers), a discard until
 * its command answers. The row shows it, and a discarded row is hidden.
 */
export type OutboxAction = { token: number; kind: "retry" | "discard"; account: string; row_id: number; operation_id: string | null };

/** The Calendar view's layouts, the TUI's `CalendarLayout`. */
export type CalendarLayout = "agenda" | "day" | "week";

/**
 * The Calendar view (PERSO-200): its layout and the local day it is
 * anchored on (`YYYY-MM-DD`), the entry under its cursor by key (account,
 * event id and day), whether an `r` waits for its answer to say how many
 * events came, and whether the calendars panel shows.
 */
export type CalendarView = { layout: CalendarLayout; anchor: string; cursor: string | null; refreshing: boolean; calendarsOpen: boolean };

/** The three answers to an invitation, `event.respond`'s words. */
export type RsvpResponse = "accept" | "tentative" | "decline";
export const RSVP_RESPONSES: readonly RsvpResponse[] = ["accept", "tentative", "decline"];

/**
 * The respond choice (`tv`, the Calendar view's `V`): the event it answers
 * (a server id, or `imip:<row_id>` for an invitation mail's), what the
 * dialog calls it, the event's summary or the email's subject, and whether
 * it is a server event, which alone may answer without telling the organizer.
 */
/**
 * The respond choice's target: `server` for a server event, which offers the
 * send-response choice, and `propose` when a tentative or a decline may
 * propose a new time (a server event whose organizer accepts proposals, as
 * far as this window knows; PERSO-255).
 */
export type RsvpDialog = { account: string; event: string; summary: string; server: boolean; propose: boolean };

/**
 * An answer this window started, from the choice until it settles or is
 * dropped; `operation_id` is null until `event_respond` answers. `summary`
 * names the event in its notice.
 */
export type RsvpRun = { token: number; account: string; event: string; response: RsvpResponse; summary: string; operation_id: string | null };

/** The New invitation form: the account it sends from. */
export type InviteDialog = { account: string };

/** A new invitation this window sent, until it settles or is dropped; `operation_id` is null until `send_invite` answers. */
export type InviteSendRun = { token: number; account: string; subject: string; operation_id: string | null };

/**
 * The event form's fields as typed (PERSO-255): `calendar` is the key
 * `account/id` of the calendar the event goes to, `start` and `end` are
 * `YYYY-MM-DDTHH:MM` on a timed event and `YYYY-MM-DD` on an all-day one
 * (the end its last day, empty for one day), the attendee lists are comma
 * separated, `reminder` is minutes, empty for the mailbox default, and
 * `showAs` is a show-as word (`busy` on a new event, the server's default;
 * an edited event's own, `unknown` included).
 */
export type EventFields = {
  calendar: string;
  title: string;
  allDay: boolean;
  start: string;
  end: string;
  location: string;
  to: string;
  optional: string;
  rooms: string;
  teams: boolean;
  reminder: string;
  noReminder: boolean;
  showAs: string;
  body: string;
  /** How the event repeats (PERSO-255). */
  repeat: RepeatFields;
};

/**
 * The event form: its fields, the calendars it offers, the transaction id the last start answered
 * (which a retry sends again, so the server makes one event), and why the
 * last attempt failed.
 */
export type EventDialog = { fields: EventFields; calendars: EventCalendar[]; transactionId: string | null; error: string | null; edit?: EventEdit | null };

/**
 * What an edit of the event form changes (PERSO-255): the event, whether
 * the user organizes it (an attendee changes the reminder and the show-as
 * only), whether it is a Teams meeting (which stays one), and the fields as
 * the form opened, which the change is read against.
 */
export type EventEdit = {
  account: string;
  event: string;
  organizer: boolean;
  online: boolean;
  original: EventFields;
  /** `occurrence` or `series` for a change to a recurring event, which `event` names: the occurrence, or the series master. */
  scope?: "occurrence" | "series" | null;
};

/**
 * The choice `E`, `D`, the card's Edit and Cancel meeting or Delete ask on
 * an occurrence of a series (PERSO-255): the change reaches this occurrence
 * or the whole series, as Outlook asks.
 */
export type EventScopeDialog = { event: CalendarEvent; remove: boolean };

/**
 * The `D` confirmation (PERSO-255): cancel a meeting the user organizes,
 * which tells its `attendees`, with a comment, or delete an event that
 * tells nobody. A confirmation a failed cancel or delete opens again
 * carries the `comment` it was sent with and why it failed.
 */
export type EventRemoveDialog = {
  account: string;
  event: string;
  summary: string;
  cancel: boolean;
  attendees: number;
  comment?: string;
  error?: string | null;
  /** `occurrence` or `series` on an occurrence of a series. */
  scope?: "occurrence" | "series" | null;
};

/**
 * A change this window started, until it settles or is dropped:
 * `operation_id` is null until its start answers. An update keeps the form
 * as it was sent, and a cancel or a delete its confirmation with the
 * comment, which a failure opens again.
 */
export type EventChangeRun = {
  token: number;
  account: string;
  summary: string;
  kind: "update" | "cancel" | "delete";
  dialog: EventDialog | null;
  removal: EventRemoveDialog | null;
  operation_id: string | null;
};

/**
 * A calendar a new event can go to (`account/id` as its key), whether it can
 * have a Teams link, and whether its backend serves the attendees'
 * free/busy (CAL-14), absent for no; its name and the server's colour, null
 * for none, for the form's picker.
 */
export type EventCalendar = {
  key: string;
  account: string;
  id: string;
  label: string;
  teams: boolean;
  freeBusy?: boolean;
  name: string;
  color: string | null;
};

/**
 * A new event this window started, until it settles or is dropped;
 * `operation_id` is null until `event_create` answers. `dialog` is the form
 * as it was sent, which a failure opens again.
 */
export type EventCreateRun = { token: number; account: string; summary: string; dialog: EventDialog; operation_id: string | null };

/**
 * The Contacts view: the account whose contacts it lists (the selection's),
 * the query the list was asked for (the search field's, once its typing
 * paused), the row under its cursor by address, and whether the search
 * field has the focus.
 */
export type ContactsView = { account: string; query: string; cursor: string | null; searching: boolean };

/**
 * The Signatures dialog (`cs`): the account whose default it sets and
 * clears, the selection's, as the TUI's overlay takes it. The signatures
 * themselves are global files.
 */
export type SignaturesDialog = { account: string };

/**
 * The Block sender chooser (`B`, PERSO-261): the sender's address, as the
 * blocked senders would hold it, and its `@domain`, each with why it is not
 * offered (null when it is); which one is picked is the dialog's own, and
 * never a refused one.
 */
export type BlockDialog = {
  address: string;
  domain: string;
  refused: { address: string | null; domain: string | null };
};

/**
 * The note prompt (PERSO-315), the TUI's `n`: what the note goes on, the
 * daemon's presets, and the step it is at. `keys` waits for a preset's
 * letter, Space for free text; `text` waits for the text line, after a
 * letter whose preset needs one, after Space, or on a note being edited;
 * `done` offers a done note's clear or a new instruction.
 */
export type NotePrompt = {
  /** The selectors the note goes on: one, several from the marks, or none for a new email. */
  selectors: string[];
  /** The account a new email goes out from; the shown list's otherwise. */
  account: string;
  /** What the prompt names: the subject, how many emails, or a new email. */
  title: string;
  presets: NotePreset[];
  /** The note on the one target, which an edit replaces; null for a new note. */
  editing: Note | null;
  step: "keys" | "text" | "done";
  /** The preset picked, null for free text. */
  preset: string | null;
  /** The text the field starts with. */
  text: string;
  /** Whether saving then sends the open notes to the agent (a preset's capital letter, PERSO-428). */
  send: boolean;
  /** Where Escape and a save go back to: the notes list the prompt was opened from, or nothing. */
  returnTo: "notes" | null;
};

/**
 * The agent the notes were handed to, in the terminal panel beside the
 * reader (PERSO-315): kept until it is closed, shown or hidden with the
 * panel, whatever mail the reader shows. `spawn` moves with each hand-off
 * and keys the session's pane.
 */
export type AgentPanel = {
  spawn: number;
  /** The batch prompt, the notes it numbers, and the day it was handed off. */
  text: string;
  ids: string[];
  date: string;
  shown: boolean;
  status:
    | { kind: "starting" }
    | { kind: "running"; session: number; command: string }
    | { kind: "exited"; code: number | null; signal: number | null }
    | { kind: "failed"; error: string };
};

/**
 * The password dialog: which password of which account it stores, `null`
 * for one password stored as both the IMAP and the SMTP one (PERSO-297).
 * The value itself lives in the dialog's own state and never in the model.
 */
export type PasswordDialog = { account: string; kind: SecretKind | null };

/**
 * The account wizard and the provider it starts on; its form lives in the
 * dialog's own state. The review writes the first config.toml when the
 * daemon has none, else appends.
 */
export type AccountWizard = { preset: "imap" | "proton" | "graph" };

/**
 * The device-code sign-in the `device_code` overlay shows, one at a time:
 * `operation_id` is null until `config_oauth2_login` answers, `cancelling`
 * is set once Cancel was asked, and `outcome` once it ended (stored, failed
 * with the daemon's or the provider's sentence, cancelled). The code itself
 * is the operation's progress, in `progress`. A `candidate` sign-in is the
 * account wizard's, of an account not written yet: the wizard shows it
 * inline instead of the overlay, and its end leaves no notice.
 */
export type SignIn = {
  token: number;
  account: string;
  candidate: boolean;
  operation_id: string | null;
  cancelling: boolean;
  outcome: { kind: "stored" | "failed" | "cancelled"; text: string } | null;
};

/** A contact index rebuild this window started, until it settles or is dropped; `operation_id` is null until `contact_rebuild` answers. */
export type RebuildRun = { token: number; account: string; operation_id: string | null };

/**
 * A sync `sync_trigger` started, until it finishes, settles or is dropped.
 * `tickLogged` is set once a failed `sync.completed` of its account logged
 * a line while it ran, so its own failure is not logged twice.
 */
export type RunningSync = { account: string; mode: SyncMode; tickLogged?: boolean };

/** How an operation ended, as `operation.finished` or `operation_settled` says, with its `result`. */
export type OperationEnd =
  | { operation_id: string; state: string; error: string | null; result?: unknown }
  | { operation_id: string; dropped: string };

export type AppState = {
  connection: ConnectionStatus;
  /** The reason of the last `disconnected`, until `reconnected` or a bootstrap. */
  disconnected: string | null;
  /** The reason of a pending `resync`, until the `rebootstrapped` that answers it. */
  resync: string | null;
  /**
   * The first screen after the bootstrap is decided: a bootstrap served an
   * account, or the config answered once a bootstrap was in. Until then a
   * bootstrap with no account keeps the connecting screen ({@link screenFor});
   * past it, an account going away mid-session leaves the shell up.
   */
  screenSettled: boolean;
  shuttingDown: boolean;
  version: VersionInfo | null;
  /** The colour theme as stored in desktop.json (src/app/theme.ts); dark until it is read. */
  theme: Theme;
  /** How the reader shows a message, as stored in desktop.json (src/app/readerMode.ts); html until it is read. */
  readerMode: ReaderMode;
  /** The embedded terminal's font, as stored in desktop.json (src/app/terminalFont.ts); unset until it is read. */
  terminalFont: TerminalFontSetting;
  /**
   * The `targetKey` of the one draft whose preview shows its send HTML rather
   * than its Markdown, which `tt` flips on a draft; never stored, and cleared
   * when the preview goes, so every draft opens on its Markdown (PERSO-136).
   */
  draftHtml: string | null;
  /**
   * The version of each draft's file a preview keys on (PERSO-272): `of`
   * counts, by `targetKey`, the `draft.changed` and `draft.invalid` events
   * that named the draft, so a write re-reads that draft's preview and no
   * other; `epoch` moves with each rebootstrap, whose missed events name no
   * draft. A Drafts list reload is not a version: a sync tick or another
   * draft's save reloads it too. `seen` is the content version the last
   * `draft.changed` carried: one with the same version (a push that landed
   * moved the draft's `server` alone) counts nothing, and one without (an
   * older daemon, a `draft.invalid`) always counts.
   */
  draftRevs: { epoch: number; of: Record<string, number>; seen: Record<string, string> };
  /**
   * Where each account's invalid Drafts rows stand (PERSO-382), by file
   * path: after the row with this id, or first when null. A file that a
   * save broke stays where its draft stood, instead of joining the invalid
   * rows at the end; it keeps that place while it does not parse.
   */
  draftPlaces: DraftPlaces;
  /**
   * The file of the selected draft the watcher removed (PERSO-382): a save
   * that broke the frontmatter drops the draft's `id:`, and the next Drafts
   * listing names the file by its stem instead. That listing selects the
   * row with this path again, if nothing else was selected meanwhile; `gen`
   * is the Drafts read it waits for, so an older answer still in flight,
   * which names the dropped id, neither selects nor ends it.
   */
  draftFollow: { account: string; path: string; gen: number } | null;
  /**
   * How many `message.body_fetched` events named each message, by
   * `readerKey` (PERSO-205): the daemon's fetch of an evicted body is over,
   * so a reader showing its "being fetched" sentence keys on this and reads
   * the body again, and no other message's reader moves.
   */
  bodyRevs: Record<string, number>;
  bootstrap: Bootstrap | null;
  accounts: Loadable<AccountInfo[]>;
  mailboxes: Record<string, Loadable<MailboxListing>>;
  /**
   * `pickTop`: the list was just opened on another mailbox, so its first
   * answer puts the cursor on the top row when nothing is selected, as the
   * TUI does (PERSO-94); the answer consumes it, and a refetch never moves
   * the cursor.
   */
  messages: Loadable<MessageList> & { key: string | null; pickTop?: boolean };
  /**
   * The shown conversation list's expanded rows, by `thread_id`; a list of
   * another mailbox starts with none.
   */
  expanded: Record<string, Expansion>;
  reader: ReaderState;
  /** The headers of the messages shown or read ahead a moment ago (src/app/readerCache.ts). */
  readerCache: ReaderCache;
  /** The way the last list move went, where the reader reads ahead while the app is idle. */
  readerAhead: 1 | -1;
  selection: Selection;
  /**
   * The selection's account was picked by a bootstrap, not by the user: the
   * first `list_accounts` answer may still move it to the default account.
   * Any user selection clears it.
   */
  selectionAuto: boolean;
  /**
   * The view shown. Outside Mail the selection, the marks, the search's
   * absence and `outboxView` stay as they were, and come back with Mail.
   */
  view: View;
  /** Search results replace the mailbox list while this is set. */
  search: SearchState | null;
  /**
   * The `seq` of the last run started. It never goes back when a search
   * ends, so a run after Escape is never taken for the one before it: the
   * search effect starts a run once per `mode:seq`, and a late answer of
   * an ended search must not land on a new one.
   */
  searchSeq: number;
  /**
   * The order every search asks for, newest first until the results
   * header's order button, `S` or the palette picks another (PERSO-273).
   */
  searchOrder: SearchOrder;
  sidebarCursor: { account: string; slug: string } | null;
  /**
   * The sidebar's hand-set expansion per account name, for the session only
   * (ticket 0147): an account with no entry is expanded while it is selected and
   * collapsed otherwise (`accountExpanded`).
   */
  sidebarExpanded: Record<string, boolean>;
  focus: Pane;
  /** Moves whenever the DOM focus should follow `focus` (keyboard-driven). */
  focusSeq: number;
  history: Pane[];
  zoomed: boolean;
  layout: Layout;
  prefs: Prefs;
  overlay: Overlay;
  /** What the `mutation` overlay shows; null whenever another overlay or none is open. */
  dialog: MutationDialog | null;
  /** What the `compose` overlay shows; null whenever another overlay or none is open. */
  composeDialog: ComposeDialog | null;
  /** What the `attachments` overlay shows; null whenever another overlay or none is open. */
  attachDialog: AttachmentDialog | null;
  /** The directory the last save went to, which the Save dialog offers next (the TUI's `last_save_dir`). */
  saveDir: string;
  /** The server-only hits a `message_fetch` is fetching, by hit key. */
  fetching: string[];
  /** Drafts open in an editor, by `targetKey`. */
  compose: Record<string, ComposeSession>;
  /**
   * The draft, by `targetKey`, whose embedded editor the reader area shows
   * in place of the selection, or, once that editor exited with 0 and no
   * session is left, whose summary it shows; null for the selection.
   */
  composeShown: string | null;
  /** What the `compose_leave` overlay asks; null whenever another overlay or none is open. */
  composeLeave: ComposeLeave | null;
  filter: string;
  notice: string | null;
  lastError: GuiError | null;
  /** Every refused URL this window heard of, oldest first. */
  intercepted: InterceptedUrl[];
  /** The last refused link, shown in the reader footer until dismissed. */
  interceptNotice: InterceptedUrl | null;
  /** Optimistic changes awaiting their command's answer, by `targetKey`. */
  pending: Record<string, PendingChange>;
  /**
   * Per list key, moved by every optimistic change and every answer that
   * settles one: a list answer requested at an older value is dropped, so a
   * reload that started before a mutation cannot bring its row back.
   */
  listGen: Record<string, number>;
  /**
   * Whether the daemon sends every change of a listing as a `list.patch`
   * (its handshake granted `LIST_PATCH_CAPABILITY`, src/app/listPatch.ts):
   * then a change the held flat list's patch describes reads nothing again,
   * and an invalidate of that list no patch follows is, by the capability's
   * contract, no reason to read it again either.
   */
  listPatches: boolean;
  /**
   * Whether the daemon sends every change of a conversation listing as a
   * `conversation.patch`, drafts and notes included (its handshake granted
   * `CONVERSATION_PATCH_CAPABILITY`, src/app/conversationPatch.ts): then the
   * held conversation list is patched, and a change elsewhere in the account
   * is no reason to read it again.
   */
  conversationPatches: boolean;
  /**
   * The patches of the held list that arrived while a read of it was out,
   * each tagged with the list's generation at arrival: an answer at
   * generation `g` gets those tagged `g` or later laid over it again, since
   * it may have been read before them. A `list.patch` (it has a `total`) is
   * laid over a flat answer, a `conversation.patch` over a conversation one.
   */
  listPatchLog: { key: string; entries: { tag: number; patch: ListPatch | ConversationPatch }[] } | null;
  /** Send holds by `operation_id`, from the bootstrap and the `send.hold_*` events. */
  holds: Record<string, HoldEntry>;
  marked: Marked;
  activity: ActivityNotice[];
  activitySeq: number;
  /**
   * Every notice this window showed, the notice line's and the activity
   * area's, and the daemon events worth a line, oldest first, the newest
   * `ACTIVITY_LOG_CAP` (src/app/activity.ts). Dismissing a notice keeps its line.
   */
  activityLog: ActivityLogEntry[];
  activityLogSeq: number;
  /** Syncs this window started, by `operation_id`. */
  syncs: Record<string, RunningSync>;
  /** `sync_trigger` calls not answered yet. */
  syncStarting: number;
  /** Operation ends that arrived while a `sync_trigger` was unanswered, for its id. */
  syncEarly: OperationEnd[];
  /** Sends this window started, in start order. */
  sends: SendRun[];
  /** Operation ends that arrived while a send was unanswered, for its id. */
  sendEarly: OperationEnd[];
  /** Each account's `outbox_list`, created on the first open or invalidation of its outbox. */
  outbox: Record<string, Loadable<OutboxListing>>;
  /** The outbox view, while it replaces the mailbox list. */
  outboxView: OutboxView | null;
  /** Retries and discards of outbox rows this window started, in start order. */
  outboxActions: OutboxAction[];
  /** Operation ends that arrived while an `outbox_retry` was unanswered, for its id. */
  outboxEarly: OperationEnd[];
  /** The outbox rows (`account#id`) whose stopped retries this window has said (PERSO-330), so each is said once. */
  retryStopsTold: ReadonlySet<string>;
  /**
   * The events of the Calendar view's days (`calendar_view`), every account
   * merged, stale again on `calendar.changed`, on every change to an
   * account's mail, on a move to other days and on every bootstrap; read
   * only while the view shows.
   */
  calendar: Loadable<CalendarLoad>;
  /** The calendars and their visibility (`calendar_list`), read with the events. */
  calendars: Loadable<CalendarInfo[]>;
  /** The Calendar view's layout, days and cursor, kept while another view shows. */
  calendarView: CalendarView | null;
  /**
   * The calendar reminders that fired and wait (`calendar_reminders`,
   * app/reminders.ts): read at every bootstrap and again at every
   * `calendar.reminders_changed`, a `calendar.reminder` added as it fires.
   */
  reminders: Loadable<CalendarReminder[]>;
  /**
   * The reader's invitation cards (`invite_get`), by `readerKey`: created
   * when the reader shows an invitation, stale again with the account's
   * calendar; only the shown one is read.
   */
  invites: Record<string, Loadable<InviteCard | null>>;
  /**
   * Why an account cannot send invitations (`invite_refusal`), for the New
   * invitation form: the daemon's Graph sentence, null when it can; absent
   * until asked.
   */
  inviteRefusals: Record<string, string | null>;
  /** What the `rsvp` overlay shows; null whenever another overlay or none is open. */
  rsvpDialog: RsvpDialog | null;
  /** RSVPs this window started, in start order. */
  rsvps: RsvpRun[];
  /** Operation ends that arrived while an `event_respond` was unanswered, for its id. */
  rsvpEarly: OperationEnd[];
  /** What the `invite` overlay shows; null whenever another overlay or none is open. */
  inviteDialog: InviteDialog | null;
  /** What the `server_search` overlay shows; null whenever another overlay or none is open. */
  serverSearchDialog: ServerSearchDialog | null;
  /** New invitations this window sent, in start order. */
  inviteSends: InviteSendRun[];
  /** Operation ends that arrived while a `send_invite` was unanswered, for its id. */
  inviteSendEarly: OperationEnd[];
  /** What the `event` overlay shows; null whenever another overlay or none is open. */
  eventDialog: EventDialog | null;
  /** A form whose create or update failed while another overlay was open: New event, or Edit on that event, opens it again. */
  keptEventDialog: EventDialog | null;
  /** New events this window started, in start order. */
  eventCreates: EventCreateRun[];
  /** Operation ends that arrived while an `event_create` was unanswered, for its id. */
  eventCreateEarly: OperationEnd[];
  /** What the `event_remove` overlay shows; null whenever another overlay or none is open. */
  eventRemoveDialog: EventRemoveDialog | null;
  /** A confirmation whose cancel or delete failed while another overlay was open: `D` on that event opens it again. */
  keptEventRemove: EventRemoveDialog | null;
  /** What the `event_scope` overlay asks about; null whenever another overlay or none is open. */
  eventScopeDialog: EventScopeDialog | null;
  /** Updates, cancels and deletes this window started, in start order. */
  eventChanges: EventChangeRun[];
  /** Operation ends that arrived while a change's start was unanswered, for its id. */
  eventChangeEarly: OperationEnd[];
  /**
   * Each account's contacts (`contact_search` of the view's query), created
   * on the first open of the Contacts view for it, stale again on every
   * open, query, written rebuild and bootstrap; only the shown one is read.
   */
  contacts: Record<string, Loadable<ContactSearch>>;
  /** The Contacts view's account, query and cursor, kept while another view shows. */
  contactsView: ContactsView | null;
  /** Contact index rebuilds this window started, in start order. */
  rebuilds: RebuildRun[];
  /** Operation ends that arrived while a `contact_rebuild` was unanswered, for its id. */
  rebuildEarly: OperationEnd[];
  /**
   * The last `operation.progress` of each operation this window awaits, by
   * `operation_id`, until it finishes, settles or is dropped. The Rust layer
   * passes only its awaited operations' reports, so another client's never land here.
   */
  progress: Record<string, Progress>;
  /**
   * Each account's signature listing (`signature_list`), created or made
   * stale by every open of the Signatures dialog or the new-draft wizard for
   * it, stale again on every `signature.changed`, every change the dialog
   * makes and every bootstrap; only the open dialog's or wizard's is read.
   */
  signatures: Record<string, Loadable<SignatureListing>>;
  /** What the `signatures` overlay shows; null whenever another overlay or none is open. */
  signaturesDialog: SignaturesDialog | null;
  /** What the `block_sender` overlay offers; null whenever another overlay or none is open. */
  blockDialog: BlockDialog | null;
  /**
   * The blocked senders (`sender_list`, PERSO-261), the one list of every
   * account: stale on every open of the Blocked senders dialog and every
   * bootstrap, read while the dialog is open, and replaced whole by every
   * `sender.blocklist_changed` and every block or unblock answer.
   */
  blockedSenders: Loadable<string[]>;
  /**
   * The notes on mail (`note_list`, PERSO-315), every account's, newest
   * first: stale on every open of the notes list and every bootstrap, read
   * while the list is open, and replaced whole by every `note.changed`.
   */
  notes: Loadable<Note[]>;
  /** What the `note_prompt` overlay shows; null whenever another overlay or none is open. */
  notePrompt: NotePrompt | null;
  /**
   * The note on the mail the reader shows (`note_get`), by its selector,
   * the band above the body, each read at the generation `gen` names: every
   * `note.changed` moves it, so the shown one is read again and an answer
   * asked before it is dropped. `listedFrom` is the first list generation
   * read after the last `note.changed` or bootstrap: a list loaded at it or
   * later still tells which rows carry a note while another event reloads it.
   */
  noteBands: { gen: number; listedFrom: number; of: Record<string, { note: Note | null; gen: number }> };
  /** The list shows only the rows with a note on them (`fN`), beside the text filter. */
  notedOnly: boolean;
  /** The agent's terminal panel, null until a hand-off opens it. */
  agent: AgentPanel | null;
  /**
   * The daemon's configuration (`config_get`), read when the Settings view
   * opens and while it shows, stale again on every `config.changed` and
   * every bootstrap.
   */
  config: Loadable<ConfigSnapshot>;
  /**
   * Whether each account's passwords and token are stored
   * (`account_credentials`), read while the Settings view shows; stale again
   * with the configuration, after a stored password and after a sign-in.
   */
  credentials: Loadable<AccountCredentials>;
  /**
   * The config.toml banner: the last `config.invalid` of this daemon
   * instance, or `config.get`'s `invalid` state, until a `config.changed`
   * says a configuration loaded or another instance answers.
   */
  configProblem: ConfigProblem | null;
  /**
   * The daemon's health checks that are not ok, the health banner's lines:
   * the bootstrap snapshot's `diagnostics`, then each
   * `diagnostic.check_changed` by name, a recovered one dropped (src/app/health.ts).
   */
  health: HealthCheck[];
  /**
   * The health lines the user dismissed, check name to the status and the
   * detail it had then: hidden while that check still says exactly that,
   * shown again once its status or detail changes or it recovers
   * (src/app/health.ts).
   */
  healthDismissed: Record<string, Dismissal>;
  /** What the `password` overlay shows; null whenever another overlay or none is open. */
  passwordDialog: PasswordDialog | null;
  /** What the `account_wizard` overlay shows; null whenever another overlay or none is open. */
  accountWizard: AccountWizard | null;
  /** The sign-in the `device_code` overlay shows, kept while it runs whatever overlay is open. */
  signIn: SignIn | null;
  /** Operation ends that arrived while `config_oauth2_login` was unanswered, for its id. */
  signInEarly: OperationEnd[];
  /** The app's own update. */
  update: UpdateState;
  /** The running version and the last successful check, once `update_status` or a check answered. */
  updateInfo: UpdateInfo | null;
};

export function initialState(prefs: Prefs = DEFAULT_PREFS): AppState {
  return {
    connection: { state: "connecting" },
    disconnected: null,
    resync: null,
    screenSettled: false,
    shuttingDown: false,
    version: null,
    // theme.ts's DEFAULT_THEME, spelled out so the model imports no command.
    theme: "dark",
    // readerMode.ts's DEFAULT_READER_MODE, spelled out for the same reason.
    readerMode: "html",
    // terminalFont.ts's DEFAULT_TERMINAL_FONT, spelled out for the same reason.
    terminalFont: { family: null, size: null },
    draftHtml: null,
    draftRevs: { epoch: 0, of: {}, seen: {} },
    draftPlaces: {},
    draftFollow: null,
    bodyRevs: {},
    bootstrap: null,
    accounts: emptyLoadable(),
    mailboxes: {},
    messages: { ...emptyLoadable<MessageList>(), key: null },
    expanded: {},
    reader: emptyReader(),
    readerCache: emptyReaderCache(),
    readerAhead: 1,
    selection: { account: null, mailbox: null, message: null, draft: null, hit: null },
    selectionAuto: false,
    view: "mail",
    search: null,
    searchSeq: 0,
    searchOrder: "newest",
    sidebarCursor: null,
    sidebarExpanded: {},
    focus: "list",
    focusSeq: 0,
    history: [],
    zoomed: false,
    layout: "wide",
    prefs,
    overlay: null,
    dialog: null,
    composeDialog: null,
    attachDialog: null,
    saveDir: DEFAULT_SAVE_DIR,
    fetching: [],
    compose: {},
    composeShown: null,
    composeLeave: null,
    filter: "",
    notice: null,
    lastError: null,
    intercepted: [],
    interceptNotice: null,
    pending: {},
    listGen: {},
    listPatches: false,
    conversationPatches: false,
    listPatchLog: null,
    holds: {},
    marked: NO_MARKS,
    activity: [],
    activitySeq: 0,
    activityLog: [],
    activityLogSeq: 0,
    syncs: {},
    syncStarting: 0,
    syncEarly: [],
    sends: [],
    sendEarly: [],
    outbox: {},
    outboxView: null,
    outboxActions: [],
    outboxEarly: [],
    retryStopsTold: new Set<string>(),
    calendar: emptyLoadable<CalendarLoad>(),
    calendars: emptyLoadable<CalendarInfo[]>(),
    calendarView: null,
    reminders: emptyLoadable<CalendarReminder[]>(),
    invites: {},
    inviteRefusals: {},
    rsvpDialog: null,
    rsvps: [],
    rsvpEarly: [],
    inviteDialog: null,
    serverSearchDialog: null,
    inviteSends: [],
    inviteSendEarly: [],
    eventDialog: null,
    keptEventDialog: null,
    keptEventRemove: null,
    eventCreates: [],
    eventCreateEarly: [],
    eventRemoveDialog: null,
    eventScopeDialog: null,
    eventChanges: [],
    eventChangeEarly: [],
    contacts: {},
    contactsView: null,
    rebuilds: [],
    rebuildEarly: [],
    progress: {},
    signatures: {},
    signaturesDialog: null,
    blockDialog: null,
    blockedSenders: emptyLoadable<string[]>(),
    notes: emptyLoadable<Note[]>(),
    notePrompt: null,
    noteBands: { gen: 1, listedFrom: 0, of: {} },
    notedOnly: false,
    agent: null,
    config: emptyLoadable(),
    credentials: emptyLoadable(),
    configProblem: null,
    health: [],
    healthDismissed: {},
    passwordDialog: null,
    accountWizard: null,
    signIn: null,
    signInEarly: [],
    update: { kind: "idle" },
    updateInfo: null,
  };
}

/** The `targetKey` of every draft a send of this window is sending. */
export function sendingKeys(s: AppState): ReadonlySet<string> {
  return sendingKeysOf(s.sends);
}

/** The drafts the sends in `sends` are sending, by target key. */
export function sendingKeysOf(sends: AppState["sends"]): ReadonlySet<string> {
  return new Set(sends.flatMap((r) => r.drafts.map((draft) => targetKey({ account: r.account, draft }))));
}

/** The refusal an action on drafts gets while one of them is being sent, else null. */
export function sendingRefusal(s: AppState, targets: Target[]): string | null {
  if (s.sends.length === 0) return null;
  const sending = sendingKeys(s);
  const busy = targets.filter((t) => "draft" in t && sending.has(targetKey(t)));
  if (busy.length === 0) return null;
  return busy.length === 1 && targets.length === 1
    ? "That draft is being sent; it cannot change until the send ends"
    : `${busy.length} of these drafts are being sent; they cannot change until the send ends`;
}

/** The holds still counting down, in arm order. */
export function liveHolds(s: AppState): HoldEntry[] {
  return Object.values(s.holds).filter((h) => h.state === "started" || h.state === "tick");
}

/**
 * The notices the activity area shows, oldest first. A cancelled hold's
 * notice stays in the model and is not shown, since the hold's own toast says so.
 */
export function shownNotices(s: AppState): ActivityNotice[] {
  return s.activity.filter((n) => n.kind !== "hold_cancelled");
}

/**
 * The notices the activity area draws: none while `!` hides them
 * (`prefs.activityHidden`), else {@link shownNotices}. Hold cards are not
 * notices and always show.
 */
export function visibleNotices(s: AppState): ActivityNotice[] {
  return s.prefs.activityHidden ? [] : shownNotices(s);
}

export const listKey = (account: string, mailbox: string): string => `${account}/${mailbox}`;
export const readerKey = (account: string, rowId: number): string => `${account}#${rowId}`;

/** The accounts in display order: `list_accounts` once loaded, else the snapshot's. */
export function accountNames(s: AppState): string[] {
  if (s.accounts.data) return s.accounts.data.map((a) => a.name);
  return s.bootstrap?.snapshot.accounts.map((a) => a.name) ?? [];
}

/** Whether the sidebar shows the account's mailboxes: a hand toggle, else only the selected account. */
export function accountExpanded(s: AppState, account: string): boolean {
  return s.sidebarExpanded[account] ?? account === s.selection.account;
}

/** An account's mailboxes: the listing once loaded, else the snapshot's rows. */
export function mailboxSlugs(s: AppState, account: string): string[] {
  const listing = s.mailboxes[account]?.data;
  if (listing) return listing.mailboxes.map((m) => m.slug);
  return s.bootstrap?.snapshot.mailboxes[account]?.map((m) => m.slug) ?? [];
}

export type Screen = "connecting" | "unavailable" | "version_mismatch" | "setup" | "shell";

/**
 * The screen at the root. Before the bootstrap the shell shows only once the
 * daemon is connected, which the Tauri side reports after its own first
 * bootstrap, past the handshake that refuses a mismatched version, and only
 * to a user whose last bootstrap served an account, so neither failure screen
 * nor the first-run setup screen follows an empty shell. At startup a
 * bootstrap with no account keeps the connecting screen until the config's
 * first read says whether this is a first run; once the first screen is
 * settled, the shell stays up until the setup screen is decided.
 */
export function screenFor(s: AppState): Screen {
  if (s.connection.state === "failed") {
    return s.connection.error.kind === "version_mismatch" ? "version_mismatch" : "unavailable";
  }
  if (!s.bootstrap) return s.connection.state === "connected" && s.prefs.hadAccounts ? "shell" : "connecting";
  if (!s.screenSettled && accountNames(s).length === 0 && s.config.data === null && s.config.error === null) return "connecting";
  return needsSetup(s) ? "setup" : "shell";
}

/**
 * First run: the daemon serves no account and has no config.toml, so the
 * setup screen with the wizard shows instead of an empty shell. With
 * accounts, or with a config.toml that names none, the shell shows.
 */
export function needsSetup(s: AppState): boolean {
  return s.bootstrap !== null && accountNames(s).length === 0 && s.config.data?.state === "absent";
}

export type Banner =
  | { kind: "reconnecting"; reason: string }
  | { kind: "resync"; reason: string }
  | { kind: "shutting_down" }
  | null;

export function bannerFor(s: AppState): Banner {
  if (s.connection.state === "reconnecting") {
    return { kind: "reconnecting", reason: s.connection.reason };
  }
  if (s.disconnected !== null) return { kind: "reconnecting", reason: s.disconnected };
  if (s.resync !== null) return { kind: "resync", reason: s.resync };
  if (s.shuttingDown) return { kind: "shutting_down" };
  return null;
}

/**
 * The list pane's local filter, shared by the pane and the keyboard moves;
 * `notedOnly` keeps the rows with a note on them (`fN`, PERSO-315), an
 * independent narrowing the text filter intersects with.
 */
export function filteredRows(list: MessageList | null, filter: string, notedOnly = false): MessageListRow[] {
  if (!list || list.kind !== "messages") return [];
  const f = filter.trim().toLowerCase();
  const rows = notedOnly ? list.rows.filter((r) => r.note !== undefined) : list.rows;
  return f ? rows.filter((r) => `${r.subject} ${r.from}`.toLowerCase().includes(f)) : rows;
}

/** Whether `account` is in conversation mode: on unless `prefs.flatListAccounts` names it (ticket 0142). */
export function conversationModeOn(s: AppState, account: string): boolean {
  return !s.prefs.flatListAccounts.includes(account);
}

/**
 * Whether `account`'s `mailbox` lists by conversation: the account is in
 * conversation mode and the mailbox is not Drafts, which stays the flat
 * `draft.list` (ticket 0142).
 */
export function listsConversations(s: AppState, account: string | null, mailbox: string | null): boolean {
  return account !== null && mailbox !== null && mailbox !== "drafts" && conversationModeOn(s, account);
}

/**
 * The conversation list's filter: the participants and the latest row's
 * subject and sender; `notedOnly` keeps the conversations a member of which
 * has a note.
 */
export function filteredConversations(list: MessageList | null, filter: string, notedOnly = false): ConversationRow[] {
  if (!list || list.kind !== "conversations") return [];
  const f = filter.trim().toLowerCase();
  const rows = notedOnly ? list.rows.filter((r) => r.note !== undefined) : list.rows;
  if (!f) return rows;
  return rows.filter((r) => `${r.latest.subject} ${r.latest.from} ${r.participants.join(" ")}`.toLowerCase().includes(f));
}

/** Whether a conversation row expands: more than one member, a draft counted. */
export function expandable(row: ConversationRow): boolean {
  return row.count > 1 || row.has_draft;
}

/** One line of a conversation list: a header, or a member under its expanded header. */
export type ConversationEntry =
  | { kind: "header"; row: ConversationRow; expanded: boolean }
  | { kind: "member"; thread_id: string; member: ThreadMessage };

/**
 * The visible sequence of a conversation list, after the filter: each
 * header, followed by its members, newest first like the list around them
 * (the expansion holds them oldest first, as `message.thread` answers), once
 * its expansion read them. A filter matches headers only; an expanded header
 * keeps its members.
 */
export function conversationEntries(
  list: MessageList | null,
  expanded: Record<string, Expansion>,
  filter: string,
  notedOnly = false,
): ConversationEntry[] {
  return filteredConversations(list, filter, notedOnly).flatMap((row): ConversationEntry[] => {
    const e = expanded[row.thread_id];
    if (!e) return [{ kind: "header", row, expanded: false }];
    const members = e.data?.messages ?? [];
    return [
      { kind: "header", row, expanded: true },
      ...[...members].reverse().map((member): ConversationEntry => ({ kind: "member", thread_id: row.thread_id, member })),
    ];
  });
}

/** Whether an entry is the one a conversation cursor names. */
export function entryAtCursor(e: ConversationEntry, c: ConversationCursor | null | undefined): boolean {
  if (!c) return false;
  return e.kind === "header"
    ? c.member === null && c.thread_id === e.row.thread_id
    : c.thread_id === e.thread_id && c.member === memberKey(e.member);
}

/** The mark and list key of a conversation header: the thread, not one of its rows. */
export function threadKey(account: string, threadId: string): string {
  return `${account}#thread:${threadId}`;
}

/**
 * A stored row as the shown list has it: a flat list's row, or the `latest`
 * of a conversation row; null when the list does not show it.
 */
export function listedRow(list: MessageList | null, account: string, rowId: number): MessageListRow | null {
  if (!list || list.account !== account) return null;
  if (list.kind === "messages") return list.rows.find((r) => r.id === rowId) ?? null;
  if (list.kind === "conversations") return list.rows.find((r) => r.latest.id === rowId)?.latest ?? null;
  return null;
}

/** The conversation row of the shown list that holds `rowId` among its `member_ids`. */
export function conversationOf(list: MessageList | null, account: string, rowId: number): ConversationRow | null {
  if (list?.kind !== "conversations" || list.account !== account) return null;
  return list.rows.find((r) => r.member_ids.includes(rowId)) ?? null;
}

/** An expanded member of the shown conversation list with this row id. */
export function expandedMember(s: AppState, account: string, rowId: number): ThreadMessage | null {
  if (s.messages.data?.kind !== "conversations" || s.messages.data.account !== account) return null;
  for (const e of Object.values(s.expanded)) {
    const m = e.data?.messages.find((x) => !x.draft_id && x.id === rowId);
    if (m) return m;
  }
  return null;
}

/**
 * A row of the Drafts list: a listed draft, or a file the listing skipped
 * because it does not parse, as an `invalid` row named by its file stem
 * (the id `draft.invalid` gives it), with why in `diagnostic`.
 */
export type DraftItem = DraftEntry & { diagnostic: string | null };

/** By account, then by file path: the id of the row an invalid row follows, or null for first (`AppState.draftPlaces`). */
export type DraftPlaces = Readonly<Record<string, Readonly<Record<string, string | null>>>>;

export function fileStem(path: string): string {
  const name = path.split(/[\\/]/).pop() ?? path;
  return name.replace(/\.md$/i, "");
}

/**
 * Every row of a Drafts listing: the drafts, then the files that do not
 * parse, except those `places` puts back where their draft stood (PERSO-382).
 */
export function draftItems(list: MessageList | null, places?: DraftPlaces): DraftItem[] {
  if (!list || list.kind !== "drafts") return [];
  const rows = unplacedDraftItems(list);
  const placed = places?.[list.account];
  if (!placed) return rows;
  const out = rows.filter((d) => !(d.status === "invalid" && d.path in placed));
  // A row placed after another placed row waits for that one; a row whose
  // row is gone joins the end.
  let waiting = rows.filter((d) => d.status === "invalid" && d.path in placed);
  while (waiting.length > 0) {
    const still: DraftItem[] = [];
    for (const d of waiting) {
      const after = placed[d.path];
      const at = after === null ? 0 : out.findIndex((r) => r.id === after) + 1;
      if (after !== null && at === 0) still.push(d);
      else out.splice(at, 0, d);
    }
    if (still.length === waiting.length) {
      out.push(...still);
      break;
    }
    waiting = still;
  }
  return out;
}

/**
 * The places of a Drafts listing's invalid rows once `list` replaces
 * `before` (PERSO-382): a file that was a draft of `before` stays after the
 * row it followed there; a file still invalid keeps its place; a file that
 * parses again leaves the map.
 */
export function placeDrafts(places: DraftPlaces, before: MessageList | null, list: MessageList): DraftPlaces {
  if (list.kind !== "drafts") return places;
  const kept = places[list.account] ?? {};
  const shown = before?.kind === "drafts" && before.account === list.account ? draftItems(before, places) : [];
  const next: Record<string, string | null> = {};
  for (const k of list.listing.skipped) {
    if (k.path in kept) {
      next[k.path] = kept[k.path];
      continue;
    }
    const i = shown.findIndex((d) => d.path === k.path && d.status !== "invalid");
    if (i >= 0) next[k.path] = i === 0 ? null : shown[i - 1].id;
  }
  if (JSON.stringify(next) === JSON.stringify(kept)) return places;
  const all = { ...places, [list.account]: next };
  if (Object.keys(next).length === 0) delete all[list.account];
  return all;
}

function unplacedDraftItems(list: Extract<MessageList, { kind: "drafts" }>): DraftItem[] {
  const listed = list.listing.drafts.map((d) => ({ ...d, diagnostic: null }));
  const ids = new Set(listed.map((d) => d.id));
  const skipped = list.listing.skipped.flatMap((k): DraftItem[] => {
    const id = fileStem(k.path);
    if (ids.has(id)) return [];
    return [
      {
        id,
        selector: `mp://${list.account}/drafts/${id}`,
        path: k.path,
        status: "invalid",
        to: null,
        cc: null,
        bcc: null,
        subject: null,
        date: null,
        valid: false,
        ready: false,
        diagnostic: k.error,
      },
    ];
  });
  return [...listed, ...skipped];
}

export function filteredDrafts(list: MessageList | null, filter: string, notedOnly = false, places?: DraftPlaces): DraftItem[] {
  const all = notedOnly ? draftItems(list, places).filter((d) => d.note !== undefined) : draftItems(list, places);
  const f = filter.trim().toLowerCase();
  return f ? all.filter((d) => `${d.subject ?? ""} ${d.to ?? ""}`.toLowerCase().includes(f)) : all;
}

/** The Drafts list is shown (not a search over it). */
export function draftsShown(s: AppState): boolean {
  return !s.search && s.messages.data?.kind === "drafts";
}

/**
 * The draft of the exit summary the reader pane shows in place of the
 * selection, once its embedded editor ended with 0 (docs/shell.md,
 * "Compose"): `composeShown` with its session forgotten. Null otherwise.
 */
export function summaryDraft(s: AppState): { account: string; draft: string } | null {
  const shown = s.composeShown;
  return shown && !s.compose[shown] ? draftOfKey(shown) : null;
}

/**
 * The `targetKey` of the draft the reader pane shows, by `ReaderPane`'s own
 * test: an embedded editor's exit summary, else a selected draft; null while
 * an embedded editor fills the pane, or when the pane shows anything else.
 */
export function readerDraftKey(s: AppState): string | null {
  const shown = s.composeShown;
  if (shown && s.compose[shown]?.kind === "embedded") return null;
  const summary = summaryDraft(s);
  if (summary) return targetKey(summary);
  const { account, draft } = s.selection;
  if (!draft || !account) return null;
  const row = filteredDrafts(s.messages.data, "").find((d) => d.id === draft);
  if (row || conversationDraft(s) === draft) return targetKey({ account, draft });
  return null;
}

/** The draft member of a conversation under the cursor (ticket 0142), else null. */
export function conversationDraft(s: AppState): string | null {
  const member = s.search ? null : s.selection.conversation?.member;
  return member?.startsWith("draft:") ? member.slice("draft:".length) : null;
}

/** The expanded member under the conversation cursor, null on a header or outside a conversation list. */
export function conversationMember(s: AppState): ThreadMessage | null {
  const c = s.search ? null : s.selection.conversation;
  if (!c?.member) return null;
  return s.expanded[c.thread_id]?.data?.messages.find((m) => memberKey(m) === c.member) ?? null;
}
