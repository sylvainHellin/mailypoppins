// The fixture backend: a stand-in for src/lib/tauri.ts that answers every
// command from clients/desktop/fixtures/*.json the way src-tauri/src/fixture.rs
// does, holds the one event Channel, and lets its driver push GuiEvents and
// menu items. Plain TypeScript with no test framework, shared by the vitest
// mock (src/test/tauri-mock.ts, which wraps the entry points in `vi.fn`) and
// the browser preview (src/fixture/preview.ts, `pnpm preview:browser`).

import accountsFx from "../../fixtures/accounts.json";
import bootstrapFx from "../../fixtures/bootstrap.json";
import calendarFx from "../../fixtures/calendar.json";
import calendarServerFx from "../../fixtures/calendar-server.json";
import configFx from "../../fixtures/config.json";
import contactsFx from "../../fixtures/contacts.json";
import draftBodiesFx from "../../fixtures/draft-bodies.json";
import draftsFx from "../../fixtures/drafts.json";
import htmlFx from "../../fixtures/html.json";
import messagesFx from "../../fixtures/messages.json";
import signaturesFx from "../../fixtures/signatures.json";
import type {
  AccountCredentials,
  RejectedLogin,
  RefusedRebuild,
  AgendaEvent,
  BlockedSenders,
  Bootstrap,
  SenderBlocked,
  SenderUnblocked,
  CalendarEvent,
  CalendarFreeBusyParams,
  CalendarFreeBusyResult,
  CalendarInfo,
  CalendarRecurrence,
  CalendarReminder,
  CalendarScheduleItem,
  DraftCreated,
  DraftEntry,
  DraftInvalid,
  DraftListing,
  DraftMessage,
  DraftPreview,
  EventCreateParams,
  EventProposedTime,
  EventUpdateParams,
  EventFrontmatter,
  HoldStatus,
  MessageListRow,
  Note,
  NoteState,
  OutboxListing,
  OutboxRow,
  RecipientOutcome,
  SearchOrder,
  ThreadListing,
  ThreadMessage,
} from "@/protocol/types";
import { FakeBridge } from "@/fixture/terminal-bridge";
import { keyOf, NoteBook, noteRefusal, type NoteTarget, type NoteWorld } from "@/fixture/notes";
import { kindOfRole } from "@/components/sidebar/icons";
import { describeRecurrence, filled } from "@/app/recurrence";
import { countsAsFailed } from "@/app/outbox";
import { stampOf } from "@/app/listPatch";
import { familyRefusal, sizeRefusal } from "@/lib/terminal-font";
import { comparableAddress, entryRefusal, mailboxAddresses, ownAddresses, ownMail, senderAddress } from "@/lib/mailbox";
import type {
  AccountDraft,
  AccountInfo,
  AgentSendOutcome,
  AgentSettings,
  ConfigSnapshot,
  ConnectionStatus,
  ContactRow,
  GuiError,
  GuiEvent,
  InterceptedUrl,
  LocalSearchHit,
  MailboxListing,
  MessageList,
  MessageMeta,
  MessageText,
  MutationAck,
  MutationBatch,
  SearchForm,
  SearchPlan,
  SecretStored,
  UpdateCheck,
  UpdateProgress,
  UpdateStatus,
  VersionInfo,
} from "@/lib/gui-types";

type FixtureRow = MessageListRow & { body?: string; attachments?: { name: string; size: number; inline?: boolean }[] };

export const fixtures = {
  bootstrap: bootstrapFx as unknown as Bootstrap,
  accounts: accountsFx.accounts as { name: string; default: boolean; backend: "imap" | "graph"; state: string; calendar_only: boolean }[],
  messages: messagesFx as unknown as Record<string, Record<string, FixtureRow[]>>,
  drafts: draftsFx as unknown as Record<string, DraftListing>,
  draftBodies: draftBodiesFx as Record<string, string>,
  /** Each row's HTML part, by row id, before a `rowShift`. */
  html: htmlFx as Record<string, string>,
  signatures: signaturesFx as { signatures: Record<string, string>; defaults: Record<string, string> },
  calendar: calendarFx as unknown as { events: Record<string, AgendaEvent[]>; ics: Record<string, string> },
  /** The server calendar (PERSO-200): calendars, events, and per account the server event of an invitation row. */
  calendarServer: calendarServerFx as unknown as {
    calendars: CalendarInfo[];
    events: CalendarEvent[];
    invites: Record<string, Record<string, string>>;
    series?: FixtureSeries[];
  },
  contacts: contactsFx as unknown as Record<string, Omit<ContactRow, "recipient">[]>,
  config: configFx as unknown as ConfigSnapshot["config"],
};

export class Channel<T> {
  onmessage: (message: T) => void = () => {};
}

const clone = <T,>(v: T): T => structuredClone(v);

/** A series the fixture's server holds: its master, which no view lists and `event_get` answers, and its rule. */
type FixtureSeries = { master: CalendarEvent; recurrence?: CalendarRecurrence };

/** How many occurrences the fixture expands a rule without a count into. */
const FIXTURE_OCCURRENCES = 3;

/**
 * fixture.rs's expansion of a series: occurrences from the master's start
 * at the rule's step (every `interval` days, weeks, months or years; the
 * weekdays and the week of the month are the daemon's), `count` of them or
 * three, none past `until`, each named by the master's id and its date.
 */
function expandSeries(master: CalendarEvent, rule: CalendarRecurrence): CalendarEvent[] {
  const step = (text: string, n: number): string => {
    const at = new Date(text.length === 10 ? `${text}T00:00:00Z` : text);
    const by = Math.max(1, rule.interval) * n;
    if (rule.frequency === "daily") at.setUTCDate(at.getUTCDate() + by);
    else if (rule.frequency === "weekly") at.setUTCDate(at.getUTCDate() + by * 7);
    else at.setUTCMonth(at.getUTCMonth() + (rule.frequency === "monthly" ? by : by * 12));
    return text.length === 10 ? at.toISOString().slice(0, 10) : at.toISOString();
  };
  const out: CalendarEvent[] = [];
  for (let n = 0; n < (rule.count ?? FIXTURE_OCCURRENCES); n++) {
    const t = master.time;
    const time: CalendarEvent["time"] =
      t.kind === "timed" ? { ...t, start: step(t.start, n), end: step(t.end, n) } : { kind: "all-day", start: step(t.start, n), end: step(t.end, n) };
    const day = time.start.slice(0, 10);
    if (rule.until && day > rule.until) break;
    out.push({ ...clone(master), id: `${master.id}-${day.split("-").join("")}`, kind: "occurrence", series_master_id: master.id, recurrence_id: time.start, time });
  }
  return out;
}

/** The fields of an update the occurrences of a series not changed apart take: its details, not its time. */
function reachedFields(changed: CalendarEvent): Partial<CalendarEvent> {
  const { summary, location, body, attendees, reminder, show_as, is_online_meeting } = changed;
  return { summary, location, body, attendees, reminder, show_as, is_online_meeting };
}

/**
 * The outbox rows the fixture seeds from the bootstrap's counts: `home`
 * has one message queued and never submitted, row 1.
 */
function seedOutbox(): Record<string, { ever_used: boolean; rows: OutboxRow[] }> {
  const out: Record<string, { ever_used: boolean; rows: OutboxRow[] }> = {};
  let id = 1;
  for (const [account, counts] of Object.entries(fixtures.bootstrap.snapshot.outbox)) {
    if (counts.queued === 0) continue;
    out[account] = {
      ever_used: true,
      rows: Array.from({ length: counts.queued }, (_, n) => ({
        id: id++,
        state: "pending_send",
        partial: false,
        never_submitted: true,
        message_id: `<queued-${n}@${account}.fixture.example>`,
        target_mailbox: null,
        updated: 1_790_000_000,
        last_error: null,
        rejected: [],
        outstanding: ["friend@example.com"],
        may_be_delivered: false,
        discarded: false,
        discard_keeps_version: false,
      })),
    };
  }
  return out;
}

/** A listing as the fixture's `send.outbox_list` answers it, counts from the rows: a `done` row only when it kept a note. */
export function outboxListing(account: string): OutboxListing {
  const o = mock.outbox[account];
  const rows = clone(o?.rows ?? []).filter((r) => r.state !== "done" || r.partial || r.last_error !== null);
  return {
    account,
    ever_used: o?.ever_used ?? false,
    rows,
    counts: {
      open: rows.filter((r) => r.state === "pending_send" || r.state === "sent_pending_append").length,
      failed: rows.filter(countsAsFailed).length,
      partial: rows.filter((r) => r.partial).length,
    },
  };
}

/** updates.rs's gate in fixture mode. */
export const UPDATE_DISABLED: UpdateCheck = { state: "disabled", current: "0.11.0", reason: "Updates are off in fixture mode." };

/** `update_status` in fixture mode, as updates.rs's gate says. */
export const UPDATE_STATUS_FIXTURE: UpdateStatus = { current: "0.1.0", enabled: false, reason: "Updates are off in fixture mode." };

/** The built-in `[agent]` as `agent_settings` answers it in fixture mode (src-tauri/src/agent.rs). */
export const FIXTURE_AGENT: AgentSettings = {
  route: "send",
  name: "pi",
  command: ["pi", "--name", "mail notes {date}", "@{batch}", "Work through these notes."],
  cwd: "/home/fixture/pi-remote",
};

/** An empty notebook whose every write emits `note.changed` with the whole list, as the daemon publishes it. */
function freshNotes(): NoteBook {
  const book = new NoteBook();
  book.onChanged = (notes: Note[]) => emitEnvelope("note.changed", { notes });
  return book;
}

export const mock = {
  connection: { state: "connected", instance_id: "fixture-instance-1", daemon_version: "0.0.0-fixture", protocol: 1, fixture: true } as ConnectionStatus,
  /** The profile `version_info` reports the app was launched on (PERSO-176), null for the default one. */
  profile: null as string | null,
  channel: null as Channel<GuiEvent> | null,
  /**
   * Every app event handler `listen` registered and its unlisten has not
   * removed, by event name. Tauri keeps each registration apart, so a
   * StrictMode remount's handler outlives the late unlisten of the first.
   */
  listeners: new Map<string, Set<(e: { payload: unknown }) => void>>(),
  /** Every `invoke`, oldest first; a password `config_probe` or `config_set_password` carried is recorded as `REDACTED`. */
  calls: [] as { cmd: string; args: Record<string, unknown> | undefined }[],
  /**
   * Told of each `invoke` as it starts and as its answer is delivered (a
   * rejection ends with `undefined`), of how long the fixture's own
   * synchronous work on an answer took, and of each event pushed on the
   * channel: the performance harness counts the calls in flight and the size
   * of their answers, and takes the fixture's work out of the app's startup
   * time (scripts/perf/).
   */
  callObserver: null as {
    start(cmd: string): void;
    end(cmd: string, result: unknown): void;
    computed?(cmd: string, ms: number): void;
    event?(type: GuiEvent["type"]): void;
  } | null,
  /**
   * A slow daemon, for the performance harness: the bootstrap that follows
   * `subscribe_events`, and every answer the daemon gives, arrive this many
   * milliseconds late, while what the Tauri layer answers itself
   * ({@link TAURI_LOCAL}) and the connection status come at once, as from a
   * daemon busy at launch. 0 is the usual immediate fixture.
   */
  daemonDelayMs: 0,
  /** A conversation's `thread_id` by member Message-ID, beside the canned thread: the harness's generated mailboxes thread their rows. */
  threads: {} as Record<string, string>,
  /** Fail a command with a GuiError-shaped rejection. */
  failing: new Map<string, unknown>(),
  /** Added to every row_id, as a daemon restart that rebuilt the store would. */
  rowShift: 0,
  /** What `intercepted_urls` drains. */
  interceptLog: [] as InterceptedUrl[],
  /** The next server search's operation id counter. */
  nextOp: 1,
  /** What `search_server_cancel` answers. */
  cancelOutcome: "cancelled" as "cancelled" | "already_settled",
  /**
   * The order `search_local` echoes: undefined echoes the one asked for, as
   * the daemon does, and null is a daemon from before PERSO-273, which echoes
   * none, so the Tauri layer answers `relevance`.
   */
  searchEcho: undefined as SearchOrder | null | undefined,
  /** What the native picker (`openPicker`) answers: a path, or null as when the user closes it. */
  picked: null as string | null,
  /** A rejection of the native picker, as when the window has none (a browser under `pnpm dev`). */
  pickerFailure: null as unknown,
  /** The options each `openPicker` call was given. */
  pickerCalls: [] as Record<string, unknown>[],
  /** The rows the commands read and the mutations change, fresh per test. */
  rows: clone(fixtures.messages),
  drafts: clone(fixtures.drafts),
  /** The holds `send_hold_status` lists and `send_cancel_hold` stops. */
  holds: clone(fixtures.bootstrap.snapshot.holds) as HoldStatus[],
  /** The revision the mock's own events carry. */
  revision: 1000,
  /** The next sync's operation id counter. */
  nextSync: 1,
  /** The syncs `sync_trigger` started and no test settled yet, oldest first, which `operation_cancel` cancels (PERSO-321). */
  syncs: [] as { operation_id: string; account: string }[],
  /**
   * Hold the next answer of a command: it is computed at the call, from the
   * rows as they are then, and delivered once the promise settles, as a read
   * that overtook a later write would be.
   */
  gates: new Map<string, Promise<unknown>>(),
  /**
   * What the `terminal_*` commands reach: the embedded editor's PTY, whose
   * calls a test reads and whose output and exit frames it pushes.
   */
  terminal: new FakeBridge(),
  /** The window's `onCloseRequested` handler, while one is registered. */
  closeHandler: null as ((event: { preventDefault(): void }) => void | Promise<void>) | null,
  /** Whether the window was destroyed, by `destroy` or by a close nothing prevented. */
  windowDestroyed: false,
  /** Every path `editor_open` was asked to open, in order. */
  editorOpens: [] as string[],
  /** What `editor_open` rejects with instead of opening, once. */
  editorFailure: null as GuiError | null,
  /** Whether the editor commands answer as the Rust layer's fixture mode does: journaled, nothing launched. */
  editorFixture: false,
  /**
   * A draft's fields the listing does not carry, by `<account>/<id>`: its body, and the
   * `signature:` frontmatter `draft.create` writes for a signature the caller named.
   */
  draftExtra: {} as Record<string, { body: string; signature?: string }>,
  /** The next minted draft id's counter. */
  nextDraft: 1,
  /** `desktop.json`'s keys, as `setting_get|set` and `editor_setting_get|set` read and write them. */
  settings: new Map<string, string>(),
  /**
   * Whether `send_draft` and `send_approved` arm a hold, as a daemon with
   * `email.send_hold_secs` above 0 does; the hold's first event is emitted
   * before the command answers, as the Rust layer can deliver it.
   */
  sendHeld: true,
  /** The next send's operation id counter. */
  nextSend: 1,
  /** Each account's outbox rows; `outbox_retry` leaves them as they are, a test settles it. */
  outbox: {} as Record<string, { ever_used: boolean; rows: OutboxRow[] }>,
  /** The next outbox retry's operation id counter. */
  nextRetry: 1,
  /** Every file the system opener was asked to open, in order. */
  opened: [] as string[],
  /** The files on the mock's disk, which `draft_attach` checks; `~` is {@link MOCK_HOME}. */
  files: new Set<string>(),
  /** Each draft's `attachments:` entries, by `<account>/<id>`. */
  draftAttachments: {} as Record<string, string[]>,
  /** The names each save directory holds, for the `_1` rule. */
  savedIn: {} as Record<string, string[]>,
  /** The next materialised handle's counter. */
  nextHandle: 1,
  /** Each account's invitation agenda, which `invite_get`, `invite_source_open` and the answers read. */
  calendar: clone(fixtures.calendar.events),
  /** The `invite.ics` of a row, by row id. */
  ics: clone(fixtures.calendar.ics),
  /** The event an email no agenda row stands for carries, by row id (`simulateInvite`'s emails). */
  invites: {} as Record<string, EventFrontmatter>,
  /** The server calendars `calendar_list` answers, visibility included. */
  calendars: clone(fixtures.calendarServer.calendars),
  /** The events `calendar_view` answers. */
  events: clone(fixtures.calendarServer.events),
  /** The series the server holds, each master with its rule. */
  series: clone(fixtures.calendarServer.series ?? []),
  /** The reminders `calendar_reminders` answers (`simulateReminder` fires one). */
  reminders: [] as CalendarReminder[],
  /** How many test notifications `reminder_notify_test` raised. */
  testNotifications: 0,
  /** The answers `event_respond` started and no test settled yet, oldest first. */
  rsvps: [] as {
    operation_id: string;
    account: string;
    event: string;
    response: string;
    comment: string | null;
    send_response: boolean;
    proposed_time: EventProposedTime | null;
    /** The proposal as UTC instants, read in this window's zone, the event's length kept when it names no end. */
    proposed_slot: { start: string; end: string } | null;
  }[],
  /** The next RSVP's operation id counter. */
  nextRsvp: 1,
  /** The invitations `send_invite` started and no test settled yet, oldest first. */
  invitesSent: [] as { operation_id: string; account: string; subject: string; to: string[] }[],
  /** The next invitation's operation id counter. */
  nextInvite: 1,
  /** The creates `event_create` started and no test settled yet, oldest first, each with the event it makes. */
  eventCreates: [] as { operation_id: string; account: string; transaction_id: string; event: CalendarEvent; series?: FixtureSeries; occurrences?: CalendarEvent[] }[],
  /** The next create's operation id counter. */
  nextEventCreate: 1,
  /** The updates, cancels and deletes `event_update`, `event_cancel` and `event_delete` started and no test settled yet, oldest first, each with what it does. */
  eventChanges: [] as {
    operation_id: string;
    account: string;
    id: string;
    kind: "update" | "cancel" | "delete";
    event: CalendarEvent | null;
    retried?: unknown;
    /** `occurrence` or `series` on an occurrence of a series; with `series`, `target` is its master's id. */
    scope?: "occurrence" | "series" | null;
    target?: string;
    rule?: CalendarRecurrence;
  }[],
  /** The next change's operation id counter. */
  nextEventChange: 1,
  /** The cancels and deletes that took an event off the server and the cache, with what each settled with, as the daemon's `calendar_removed_events`: a repeat of the same call counts as done with that result. */
  removedEvents: [] as { account: string; id: string; kind: "cancel" | "delete"; result: unknown; scope?: string | null }[],
  /** Each account's contact index, ranked, as `contact.search` rows. */
  contacts: clone(fixtures.contacts),
  /** The rebuilds `contact_rebuild` started and no test settled yet, oldest first. */
  rebuilds: [] as { operation_id: string; account: string }[],
  /** The next rebuild's operation id counter. */
  nextRebuild: 1,
  /** The cache guard's refusal the next `contact_search` reports in `rebuild`, armed by a test. */
  searchRebuildRefused: null as RefusedRebuild | null,
  /** The vCard drafts `contact_vcard_draft` wrote, oldest first. */
  vcards: [] as { account: string; id: string; vcf: string }[],
  /** The signatures and each account's default, what the `signature_*` commands read and change. */
  signatures: clone(fixtures.signatures),
  /** The blocked senders, lowercase and sorted, what the `sender_*` commands read and change (PERSO-261). */
  blocked: [] as string[],
  /** The notes on mail, what the `note_*` commands read and change (PERSO-315); every write emits `note.changed`. */
  notes: freshNotes(),
  /** Every `agent_paseo` start, oldest first: the batch prompt and the date. */
  paseoRuns: [] as { text: string; date: string }[],
  /** What `agent_settings` answers: the built-in `[agent]`, which sends through hc. */
  agent: { ...FIXTURE_AGENT },
  /** What `agent_send` answers: an outcome, or the error it throws (a refusal is `setup`). */
  agentSendAnswer: "started" as AgentSendOutcome | GuiError,
  /** `config.get`'s `state`: `absent` makes `config_open` refuse with fixture.rs's `NO_CONFIG`. */
  configState: "ok" as "ok" | "absent" | "invalid",
  /** Whether the daemon's log file exists, which `log_open` checks. */
  logExists: true,
  /** `config.get`'s `revision`, which every accepted `config_reload` moves. */
  configRevision: 0,
  /** fixture.rs's `config_invalid`: config.toml holds a line the next `config_reload` refuses. */
  configInvalid: false,
  /** Whether `config_open` read config.toml, which `config_reload_if_changed` compares with (PERSO-325). */
  configOpened: false,
  /** A save of config.toml since `config_open` or the last `config_reload_if_changed` read it. */
  configSaved: false,
  /** Every `config_set_password`, as fixture.rs journals it: the value redacted, a null kind for one password stored as both. */
  passwords: [] as { account: string; kind: string | null; value: string }[],
  /** The logins the server rejected (PERSO-296): `account_credentials` lists them in `rejected_logins`, and a `config_set_password` of the account lets go of them, as the daemon forgets its refusals. */
  loginRejected: [] as { account: string; login: RejectedLogin }[],
  /** What a fixture IMAP server's `config_probe` lists, null for `PROBE_IMAP_MAILBOXES`. */
  probeListing: null as string[] | null,
  /** What `subscribe_events` and `bootstrap` answer; `config_add_account` and `config_init` add to it. */
  bootstrap: clone(fixtures.bootstrap),
  /** What `account_list` lists. */
  accounts: clone(fixtures.accounts),
  /** The effective configuration `config_get` answers. */
  config: clone(fixtures.config),
  /** The sign-ins `config_oauth2_login` started and no test ended yet, oldest first; `staged` for a wizard candidate's. */
  signIns: [] as { operation_id: string; account: string; staged: boolean }[],
  /** The candidates whose approved sign-in is staged until `config_add_account` or `config_init` promotes it. */
  stagedSignIns: new Set<string>(),
  /** The next sign-in's operation id counter. */
  nextSignIn: 1,
  /** What `update_check` answers: by default fixture mode's `disabled`, as updates.rs's gate says. */
  updateCheck: { ...UPDATE_DISABLED } as UpdateCheck,
  /** What `update_status` answers: by default fixture mode's, updates off. */
  updateStatus: { ...UPDATE_STATUS_FIXTURE } as UpdateStatus,
  /** The installs `update_install` started and no test ended yet, oldest first. */
  updateInstalls: [] as { channel: Channel<UpdateProgress>; resolve: () => void; reject: (why: string) => void }[],
  /** What `update_restart` rejects with, or null to answer. */
  updateRestartFailure: null as string | null,
};

/** Send one message on the oldest running install's channel. */
export function updateProgress(progress: UpdateProgress): void {
  const install = mock.updateInstalls[0];
  if (!install) throw new Error("no update_install is running");
  install.channel.onmessage(progress);
}

/** End the oldest running install: `finished` then the answer, or a rejection with `fail`. */
export function settleUpdateInstall(opts: { fail?: string } = {}): void {
  const install = mock.updateInstalls.shift();
  if (!install) throw new Error("no update_install is running");
  if (opts.fail !== undefined) return install.reject(opts.fail);
  install.channel.onmessage({ type: "finished" });
  install.resolve();
}

/** Emit an app event as `@tauri-apps/api/event`'s `emit` would reach `listen`. */
export function emitAppEvent(event: string, payload: unknown): void {
  for (const h of [...(mock.listeners.get(event) ?? [])]) h({ payload });
}

/** fixture.rs's `DEVICE_CODE_MESSAGE`, the device-code progress's message. */
export const DEVICE_CODE_MESSAGE = "https://microsoft.com/devicelogin FXTR-CODE";

/** fixture.rs's `OAUTH_DENIED`, why an `oauth_deny` sign-in failed. */
export const OAUTH_DENIED = "Authorization was declined by the user.";

/** fixture.rs's `PROBE_WRONG_PASSWORD`, the one password a probe refuses. */
export const PROBE_WRONG_PASSWORD = "wrong-password";

/** fixture.rs's `probe_refused`, what the server says to it. */
export function probeRefused(check: string): string {
  return check === "smtp"
    ? "SMTP authentication failed: 535 5.7.8 Authentication credentials invalid"
    : "IMAP login failed: [AUTHENTICATIONFAILED] Authentication failed.";
}

/** fixture.rs's `PROBE_IMAP_MAILBOXES`, what a fixture IMAP server lists. */
export const PROBE_IMAP_MAILBOXES = ["INBOX", "Archive", "Drafts", "Sent", "Spam", "Trash", "Lists/rust"];

/** fixture.rs's `PROBE_GRAPH_FOLDERS`, what a fixture Graph account lists. */
export const PROBE_GRAPH_FOLDERS = ["Inbox", "Archive", "Drafts", "Sent Items", "Deleted Items", "Junk Email"];

/** The daemon's refusal of a token candidate named like a configured account with no staged sign-in. */
export function probeConfiguredRefusal(name: string): string {
  return (
    `${name} is a configured account: a candidate of that name is probed only with the token its own sign-in staged, ` +
    `never with the configured account's; sign the candidate in first (config.oauth2_login with candidate), ` +
    `or probe the configured account through its configured settings`
  );
}

/**
 * fixture.rs's `config_absent`, before the app starts: the daemon has no
 * config.toml and serves no account.
 */
export function simulateConfigAbsent(): void {
  mock.configState = "absent";
  mock.accounts = [];
  mock.config = { ...clone(fixtures.config), accounts: [] };
  mock.bootstrap = {
    ...clone(fixtures.bootstrap),
    snapshot: { ...clone(fixtures.bootstrap.snapshot), accounts: [], mailboxes: {}, drafts: {}, outbox: {}, holds: [], diagnostics: [] },
  };
  mock.holds = [];
  mock.outbox = {};
}

/** The oldest waiting sign-in reports its device code, as fixture.rs does after `DEVICE_CODE_DELAY`. */
export function reportDeviceCode(): string {
  const run = mock.signIns[0];
  if (!run) throw new Error("no sign-in is waiting for its code");
  emitEnvelope("operation.progress", { operation_id: run.operation_id, phase: "device_code", done: 0, total: null, message: DEVICE_CODE_MESSAGE });
  return run.operation_id;
}

/** fixture.rs's `oauth_approve` (stored) or `oauth_deny` (failed): the oldest waiting sign-in ends. */
export function settleSignIn(opts: { deny?: boolean } = {}): string {
  const run = mock.signIns.shift();
  if (!run) throw new Error("no sign-in is waiting to settle");
  if (opts.deny) {
    emitEnvelope("operation.finished", { operation_id: run.operation_id, state: "failed", error: { code: -32603, message: OAUTH_DENIED } });
  } else {
    if (run.staged) mock.stagedSignIns.add(run.account);
    emitEnvelope("operation.finished", {
      operation_id: run.operation_id,
      state: "succeeded",
      result: { stored: true, staged: run.staged, account: run.account, kind: "graph", key: `oauth2-token-${run.account}` },
    });
  }
  return run.operation_id;
}

/**
 * The daemon's refusal of an account naming the retired `auth_method = "oauth2"`
 * (`retired_oauth2_message` in crates/mp-core/src/config.rs).
 */
export function retiredOauth2Message(account: string): string {
  return (
    `account "${account}" uses auth_method = "oauth2" (Microsoft sign-in over IMAP and SMTP), which mailypoppins no longer supports. ` +
    `For Microsoft 365, set auth_method = "graph" and run \`mp config oauth2-login --account ${shellWord(account)}\`; for on-premises Exchange, ` +
    `remove the auth_method line and store the password with \`mp config set-password --account ${shellWord(account)}\`.`
  );
}

/**
 * `mp_core::mp_command::quote`: `word` as a POSIX shell reads it back, as is when it is made of letters, digits and `_.@-` alone,
 * else in single quotes, each `'` in it closed, escaped and reopened, so a printed command pastes as printed.
 */
export function shellWord(word: string): string {
  if (/^[A-Za-z0-9_.@-]+$/.test(word)) return word;
  return `'${word.replace(/'/g, "'\\''")}'`;
}

/** fixture.rs's `configure_account`: the account is served at once, ready, with Inbox, Archive and Sent. */
function configureAccount(account: AccountDraft): string {
  const name = account.name;
  mock.stagedSignIns.delete(name);
  const auth = account.auth_method ?? "password";
  mock.accounts.push({ name, default: mock.accounts.length === 0, backend: auth === "graph" ? "graph" : "imap", state: "ready", calendar_only: false });
  mock.bootstrap.snapshot.accounts.push({
    name,
    state: "ready",
    sync_health: { state: "ok", reason: null, at: "2026-07-02T09:14:03+02:00" },
  });
  mock.bootstrap.snapshot.mailboxes[name] = [
    { role: "inbox", slug: "inbox", label: "Inbox", total: 0, unread: 0, badge: 0 },
    { role: "archive", slug: "archive", label: "Archive", total: 0, unread: 0, badge: 0 },
    { role: "sent", slug: "sent", label: "Sent", total: 0, unread: 0, badge: 0 },
  ] as Bootstrap["snapshot"]["mailboxes"][string];
  mock.rows[name] = { inbox: [], archive: [], sent: [] };
  const server = (s: AccountDraft["smtp"], port: number) => ({ host: s?.host ?? "", port: s?.port ?? port, username: s?.username ?? "" });
  mock.config.accounts.push({
    name,
    default_from: account.default_from ?? "",
    auth_method: auth,
    smtp: server(account.smtp, 465),
    imap: server(account.imap, 993),
    oauth2: account.oauth2 ?? null,
    // The wizard names no calendar backend: the auth method decides it.
    calendar_backend: null,
    ews: null,
    caldav: null,
  } as ConfigSnapshot["config"]["accounts"][number]);
  mock.configState = "ok";
  mock.configRevision += 1;
  emitEnvelope("config.changed", { added: [name], updated: [], removed: [], config_revision: mock.configRevision });
  return name;
}

/** fixture.rs's `CONFIG_INVALID_MESSAGE`, why `config_reload` refuses after `config_invalid`. */
export const CONFIG_INVALID_MESSAGE = "key with no value, expected `=`";

/** The line of config.toml the mock's `config_invalid` breaks: the template's 29 lines, then the appended one. */
export const CONFIG_INVALID_AT = 30;

/** fixture.rs's `config.reload`: the refusal after `config_invalid`, else an empty swap. */
function reloadMockConfig(): { added: string[]; updated: string[]; removed: string[] } {
  if (mock.configInvalid) {
    emitEnvelope("config.invalid", { path: MOCK_CONFIG_PATH, line: CONFIG_INVALID_AT, message: CONFIG_INVALID_MESSAGE });
    throw { kind: "protocol", message: CONFIG_INVALID_MESSAGE, code: -32007 };
  }
  mock.configRevision += 1;
  emitEnvelope("config.changed", { added: [], updated: [], removed: [], config_revision: mock.configRevision });
  return { added: [], updated: [], removed: [] };
}

/** Where `config_open` opens config.toml in the mock, `config.get`'s `path`. */
export const MOCK_CONFIG_PATH = "/fixture/config.toml";

/** Where `log_open` opens the daemon log in the mock, `diagnostic.log_path`'s answer. */
export const MOCK_LOG_PATH = "/fixture/logs/mailypoppins-2026-09-30.log";

/** daemon_files.rs's `MESSAGE_GONE`. */
export const MESSAGE_GONE = "Open failed: that message is no longer in the store";

/** daemon_files.rs's `NO_CONFIG`. */
export const NO_CONFIG = "There is no config.toml yet; add an account first";

/** fixture.rs's `GRAPH_INVITE_REFUSAL`, the daemon's `send.invite` refusal of a Graph account. */
export const GRAPH_INVITE_REFUSAL =
  "Sending an invitation by mail is not supported for Graph accounts yet (Graph calendar send is tracked by #0036, blocked on #0035). Use an SMTP-configured account.";

/** fixture.rs's `GRAPH_RSVP_REFUSAL`, what the probe answers for `home`. */
export const GRAPH_RSVP_REFUSAL = "RSVP is not supported for Graph accounts yet (#0036, blocked on #0035)";

/** fixture.rs's `SEND_FAIL_REASON`, what `rsvp_fail` fails an RSVP with. */
export const SEND_FAIL_REASON = "421 4.7.0 fixture: the server closed the connection";

/** The home directory `~` expands to in the mock. */
export const MOCK_HOME = "/home/fixture";

/** The files the mock's disk starts with. */
export const MOCK_FILES = [`${MOCK_HOME}/Documents/report.pdf`, `${MOCK_HOME}/Documents/plan.pdf`];

export function resetMock(): void {
  mock.connection = { state: "connected", instance_id: "fixture-instance-1", daemon_version: "0.0.0-fixture", protocol: 1, fixture: true };
  mock.profile = null;
  mock.channel = null;
  mock.listeners.clear();
  mock.calls = [];
  mock.callObserver = null;
  mock.daemonDelayMs = 0;
  mock.threads = {};
  mock.failing.clear();
  mock.rowShift = 0;
  mock.interceptLog = [];
  mock.nextOp = 1;
  mock.cancelOutcome = "cancelled";
  mock.searchEcho = undefined;
  mock.picked = null;
  mock.pickerFailure = null;
  mock.pickerCalls = [];
  mock.rows = clone(fixtures.messages);
  mock.drafts = clone(fixtures.drafts);
  mock.holds = clone(fixtures.bootstrap.snapshot.holds);
  mock.revision = 1000;
  mock.nextSync = 1;
  mock.syncs = [];
  mock.gates.clear();
  mock.terminal = new FakeBridge();
  mock.closeHandler = null;
  mock.windowDestroyed = false;
  mock.editorOpens = [];
  mock.editorFailure = null;
  mock.editorFixture = false;
  mock.draftExtra = {};
  mock.nextDraft = 1;
  mock.settings.clear();
  mock.sendHeld = true;
  mock.nextSend = 1;
  mock.outbox = seedOutbox();
  mock.nextRetry = 1;
  mock.opened = [];
  mock.files = new Set(MOCK_FILES);
  mock.draftAttachments = {};
  mock.savedIn = {};
  mock.nextHandle = 1;
  mock.calendar = clone(fixtures.calendar.events);
  mock.ics = clone(fixtures.calendar.ics);
  mock.invites = {};
  mock.calendars = clone(fixtures.calendarServer.calendars);
  mock.events = clone(fixtures.calendarServer.events);
  mock.series = clone(fixtures.calendarServer.series ?? []);
  mock.reminders = [];
  mock.testNotifications = 0;
  mock.rsvps = [];
  mock.nextRsvp = 1;
  mock.invitesSent = [];
  mock.nextInvite = 1;
  mock.eventCreates = [];
  mock.nextEventCreate = 1;
  mock.eventChanges = [];
  mock.nextEventChange = 1;
  mock.removedEvents = [];
  mock.contacts = clone(fixtures.contacts);
  mock.rebuilds = [];
  mock.nextRebuild = 1;
  mock.searchRebuildRefused = null;
  mock.vcards = [];
  mock.signatures = clone(fixtures.signatures);
  mock.blocked = [];
  mock.notes = freshNotes();
  mock.paseoRuns = [];
  mock.agent = { ...FIXTURE_AGENT, command: [...FIXTURE_AGENT.command] };
  mock.agentSendAnswer = "started";
  mock.configState = "ok";
  mock.logExists = true;
  mock.configRevision = 0;
  mock.configInvalid = false;
  mock.configOpened = false;
  mock.configSaved = false;
  mock.passwords = [];
  mock.loginRejected = [];
  mock.probeListing = null;
  mock.bootstrap = clone(fixtures.bootstrap);
  mock.accounts = clone(fixtures.accounts);
  mock.config = clone(fixtures.config);
  mock.signIns = [];
  mock.stagedSignIns = new Set();
  mock.nextSignIn = 1;
  mock.updateCheck = { ...UPDATE_DISABLED };
  mock.updateStatus = { ...UPDATE_STATUS_FIXTURE };
  mock.updateInstalls = [];
  mock.updateRestartFailure = null;
}

/**
 * `mp_core::addresses::format_recipient`: the name quoted when it holds a character outside atext and spaces;
 * the bare address when there is no name or it only repeats the address.
 */
export function formatRecipient(name: string, address: string): string {
  const n = name.trim();
  if (!n || n.toLowerCase() === address.trim().toLowerCase()) return address;
  const atext = /^[A-Za-z0-9!#$%&'*+\-/=?^_`{|}~. \t]*$/.test(n);
  const quoted = atext ? n : `"${n.replace(/\\/g, "\\\\").replace(/"/g, '\\"')}"`;
  return `${quoted} <${address}>`;
}

/**
 * The end of the oldest sync not settled yet: `succeeded` with no outcome to
 * report, the way a pass that found nothing new ends, or, with `silent`, no
 * end at all, as a pass that ended on its own while its finish is still on
 * the way (PERSO-321).
 */
export function settleSync(opts: { silent?: boolean } = {}): string {
  const run = mock.syncs.shift();
  if (!run) throw new Error("no sync is waiting to settle");
  if (!opts.silent) {
    emitEnvelope("operation.finished", { operation_id: run.operation_id, state: "succeeded", result: { blocked: false, outcome: null } });
  }
  return run.operation_id;
}

/**
 * fixture.rs's rebuild end: the oldest rebuild not settled yet settles
 * `written` with the index's size, or with `saved` the cache guard's
 * refusal (`refused_shrunk`: 3 found; `refused_empty`: none; the index
 * kept either way), or with `fail` fails with that message.
 */
export function settleRebuild(opts: { saved?: "refused_empty" | "refused_shrunk"; fail?: string } = {}): string {
  const run = mock.rebuilds.shift();
  if (!run) throw new Error("no rebuild is waiting to settle");
  if (opts.fail) {
    emitEnvelope("operation.finished", { operation_id: run.operation_id, state: "failed", error: { code: -32603, message: opts.fail } });
    return run.operation_id;
  }
  const indexed = (mock.contacts[run.account] ?? []).length;
  const saved = opts.saved ?? "written";
  const found = saved === "refused_shrunk" ? 3 : saved === "refused_empty" ? 0 : indexed;
  // The daemon announces a written index to every client before the settle.
  if (saved === "written") emitEnvelope("contact.changed", { account: run.account, contacts: indexed });
  emitEnvelope("operation.finished", {
    operation_id: run.operation_id,
    state: "succeeded",
    result: {
      account: run.account,
      contacts: found,
      kept: saved === "written" ? 0 : indexed,
      saved,
      cache_path: `/fixture/accounts/${run.account}/contacts-cache.json`,
    },
  });
  return run.operation_id;
}

/** fixture.rs's invitation end: the oldest invitation settles with every recipient delivered, or fails with `fail`. */
export function settleInvite(opts: { fail?: boolean; refused?: number } = {}): string {
  const run = mock.invitesSent.shift();
  if (!run) throw new Error("no invitation is waiting to settle");
  if (opts.fail) {
    emitEnvelope("operation.finished", { operation_id: run.operation_id, state: "failed", error: { code: -32603, message: SEND_FAIL_REASON } });
    return run.operation_id;
  }
  const refused = opts.refused ?? 0;
  emitEnvelope("state.invalidate", { resource: `mailbox:${run.account}/sent`, scope: { query: "counts" } });
  emitEnvelope("operation.finished", {
    operation_id: run.operation_id,
    state: "succeeded",
    result: {
      account: run.account,
      selector: null,
      message_id: `<${run.operation_id}@fixture.example>`,
      status_line: "sent + saved",
      recipients: run.to.map((address, i) => ({
        address,
        role: "To",
        delivered: i < run.to.length - refused,
        error: i < run.to.length - refused ? null : SEND_REFUSED_REASON,
      })),
      sent_copy: "filed",
      settle_error: null,
    },
  });
  return run.operation_id;
}

/**
 * fixture.rs's `event.create` end: the oldest create not settled yet joins
 * the server calendar with `calendar.changed` and settles an
 * `EventWriteResult`, or with `fail` fails with the server's refusal.
 */
export function settleEventCreate(opts: { fail?: boolean } = {}): string {
  const run = mock.eventCreates.shift();
  if (!run) throw new Error("no create is waiting to settle");
  if (opts.fail) {
    emitEnvelope("operation.finished", {
      operation_id: run.operation_id,
      state: "failed",
      error: { code: -32603, message: "Graph refused the new event: HTTP 503" },
    });
    return run.operation_id;
  }
  if (run.series) {
    if (!mock.series.some((x) => x.master.account === run.account && x.master.transaction_id === run.transaction_id)) {
      mock.series.push(run.series);
      mock.events.push(...(run.occurrences ?? []));
    }
  } else if (!mock.events.some((e) => e.account === run.account && e.transaction_id === run.transaction_id)) mock.events.push(run.event);
  emitEnvelope("calendar.changed", { account: run.account });
  emitEnvelope("operation.finished", {
    operation_id: run.operation_id,
    state: "succeeded",
    result: { account: run.account, event: run.event, transaction_id: run.transaction_id, invited: run.event.attendees.map((a) => a.email) },
  });
  return run.operation_id;
}

/**
 * fixture.rs's `event.update`, `event.cancel` and `event.delete` end: the
 * oldest change not settled yet lands on the server calendar with
 * `calendar.changed` and settles the daemon's result, or with `fail` fails
 * with the server's refusal. With `dropped` the change lands as it would and
 * the client hears `operation_dropped` instead, as when the daemon restarted
 * after the server answered. A cancel or delete that landed is remembered,
 * so a retry of the same call counts as done; a retry settles with the first
 * call's result and reaches the server no more.
 */
export function settleEventChange(opts: { fail?: boolean; dropped?: boolean } = {}): string {
  const run = mock.eventChanges.shift();
  if (!run) throw new Error("no event change is waiting to settle");
  if (opts.fail) {
    emitEnvelope("operation.finished", {
      operation_id: run.operation_id,
      state: "failed",
      error: { code: -32603, message: `Graph refused the ${run.kind}: HTTP 503` },
    });
    return run.operation_id;
  }
  if (run.retried !== undefined) {
    emitEnvelope("operation.finished", { operation_id: run.operation_id, state: "succeeded", result: run.retried });
    return run.operation_id;
  }
  const scope = run.scope ?? null;
  let before: CalendarEvent | null;
  if (scope === "series") {
    const master = run.target ?? run.id;
    const series = mock.series.find((x) => x.master.account === run.account && x.master.id === master);
    before = series?.master ?? null;
    if (run.event && series) {
      series.master = run.event;
      if (run.rule) series.recurrence = run.rule;
      const reached = reachedFields(run.event);
      mock.events = mock.events.map((e) =>
        e.account === run.account && e.series_master_id === master && e.kind === "occurrence" ? { ...e, ...reached } : e,
      );
    } else if (!run.event) {
      mock.series = mock.series.filter((x) => x !== series);
      mock.events = mock.events.filter((e) => !(e.account === run.account && e.series_master_id === master));
    }
  } else {
    const at = mock.events.findIndex((e) => e.account === run.account && e.id === run.id);
    before = at >= 0 ? mock.events[at] : null;
    if (run.event && at >= 0) mock.events[at] = run.event;
    else if (!run.event && at >= 0) mock.events.splice(at, 1);
  }
  emitEnvelope("calendar.changed", { account: run.account });
  const scoped = scope ? { scope } : {};
  const recipients = ((run.kind === "update" ? run.event : before)?.attendees ?? []).map((a) => a.email);
  const reached = run.id.startsWith("imip:") ? imipReached(recipients) : { told: recipients };
  const result =
    run.kind === "update"
      ? { account: run.account, event: run.event, ...scoped, ...unreachedFields(reached) }
      : run.kind === "cancel"
        ? { account: run.account, event: run.id, notified: reached.told, ...scoped, ...unreachedFields(reached) }
        : { account: run.account, event: run.id, ...scoped };
  if (run.kind !== "update") {
    mock.removedEvents = mock.removedEvents.filter((r) => !(r.account === run.account && r.id === run.id));
    mock.removedEvents.push({ account: run.account, id: run.id, kind: run.kind, result, scope });
  }
  if (opts.dropped) {
    emit({ type: "operation_dropped", operation_id: run.operation_id, kind: "event_change", reason: "the daemon restarted" });
    return run.operation_id;
  }
  emitEnvelope("operation.finished", { operation_id: run.operation_id, state: "succeeded", result });
  return run.operation_id;
}

/** fixture.rs's `IMIP_DEFERRED_REASON`: why the server deferred an attendee on `queued.example`. */
export const IMIP_DEFERRED_REASON = "451 4.7.1 fixture: try again later";
/** fixture.rs's `IMIP_NO_VERDICT_REASON`: why an attendee on `parked.example` has no verdict. */
export const IMIP_NO_VERDICT_REASON = "fixture: connection reset before the 250";
/** fixture.rs's `SEND_REFUSED_REASON`: why the server refused an attendee on `refused.example` for good. */
export const SEND_REFUSED_REASON = "550 5.1.1 fixture: no such mailbox";

type ImipReached = { told: string[]; queued?: RecipientOutcome[]; parked?: RecipientOutcome[]; refused?: RecipientOutcome[] };

/**
 * fixture.rs's `imip_reached`: what an invitation mail's change did for each
 * of `recipients`, read off its domain as the daemon reads the server's
 * verdicts: `queued.example` deferred (it waits in the outbox), `parked.example`
 * with no verdict (parked there), `refused.example` refused for good, any
 * other told.
 */
function imipReached(recipients: string[]): ImipReached {
  const out: Required<ImipReached> = { told: [], queued: [], parked: [], refused: [] };
  const outcome = (address: string, error: string): RecipientOutcome => ({ address, role: "To", delivered: false, error, nothing_sent: false });
  for (const address of recipients) {
    const domain = address.slice(address.lastIndexOf("@") + 1).toLowerCase();
    if (domain === "queued.example") out.queued.push(outcome(address, IMIP_DEFERRED_REASON));
    else if (domain === "parked.example") out.parked.push(outcome(address, IMIP_NO_VERDICT_REASON));
    else if (domain === "refused.example") out.refused.push(outcome(address, SEND_REFUSED_REASON));
    else out.told.push(address);
  }
  return out;
}

/** The `queued`, `parked` and `refused` of a settled change, each absent when empty, as the daemon writes them. */
function unreachedFields(reached: ImipReached): Partial<Record<"queued" | "parked" | "refused", RecipientOutcome[]>> {
  const out: Partial<Record<"queued" | "parked" | "refused", RecipientOutcome[]>> = {};
  for (const key of ["queued", "parked", "refused"] as const) {
    const list = reached[key] ?? [];
    if (list.length > 0) out[key] = list;
  }
  return out;
}

/** The event row `rowId` of `account` carries: its agenda row's, else the version an email delivered. */
function inviteEvent(account: string, rowId: number): EventFrontmatter | null {
  const row = (mock.calendar[account] ?? []).find((e) => e.row_id === rowId);
  if (row) return clone(row.event);
  return findRow(account, rowId) ? clone(mock.invites[String(rowId)] ?? null) : null;
}

/**
 * fixture.rs's `event.respond` end: the oldest answer not settled yet (or
 * `operationId`) settles with the event's own response changed (and on an
 * `imip:` event its agenda row's) and `calendar.changed`, or with `fail`,
 * fails with an SMTP error after a `failed` outbox row, as after
 * `rsvp_fail`. `delivered: false` settles a reply no recipient took yet.
 */
export function settleRsvp(opts: { fail?: boolean; delivered?: boolean; operationId?: string } = {}): string {
  const at = opts.operationId ? mock.rsvps.findIndex((r) => r.operation_id === opts.operationId) : 0;
  const [run] = mock.rsvps.splice(at, 1);
  if (!run) throw new Error("no answer is waiting to settle");
  const rowId = run.event.startsWith("imip:") ? Number(run.event.slice("imip:".length)) : null;
  const e = rowId === null ? undefined : ((mock.calendar[run.account] ?? []).find((x) => x.row_id === rowId)?.event ?? mock.invites[String(rowId)]);
  const server = mock.events.find((x) => x.account === run.account && x.id === run.event);
  if (opts.fail) {
    const o = (mock.outbox[run.account] ??= { ever_used: true, rows: [] });
    o.rows.push({
      id: 100 + mock.nextRsvp,
      state: "failed",
      partial: false,
      never_submitted: false,
      message_id: `<fixture-rsvp-${run.operation_id}@fixture.example>`,
      target_mailbox: "Sent",
      updated: 1_790_000_000,
      last_error: SEND_FAIL_REASON,
      rejected: [],
      outstanding: [e?.organizer ?? server?.organizer?.email ?? ""],
      may_be_delivered: true,
      discarded: false,
      // A reply is no invitation version: its discard keeps nothing.
      discard_keeps_version: false,
    });
    emitEnvelope("state.invalidate", { resource: `outbox:${run.account}`, scope: { query: "counts" } });
    emitEnvelope("operation.finished", { operation_id: run.operation_id, state: "failed", error: { code: -32603, message: SEND_FAIL_REASON } });
    return run.operation_id;
  }
  const status = run.response === "accept" ? "accepted" : run.response === "decline" ? "declined" : "tentative";
  if (e) {
    e.rsvp = status;
    for (const a of e.attendees ?? []) if (a.address === "me@example.com") a.status = status;
  }
  if (server) {
    server.own_response = status;
    for (const a of server.attendees) if (a.email === "me@example.com") a.status = status;
  }
  if (rowId !== null) emitEnvelope("state.invalidate", { resource: `mailbox:${run.account}/sent`, scope: { query: "counts" } });
  emitEnvelope("calendar.changed", { account: run.account });
  emitEnvelope("operation.finished", {
    operation_id: run.operation_id,
    state: "succeeded",
    result: {
      account: run.account,
      event: run.event,
      response: run.response,
      comment: run.comment,
      send_response: run.send_response,
      via: rowId === null ? "server" : "imip",
      delivered: run.send_response && (opts.delivered ?? true),
      ...(run.proposed_slot ? { proposed_time: run.proposed_slot } : {}),
    },
  });
  return run.operation_id;
}

/** fixture.rs's `PROPOSAL_WITH_ACCEPT_REFUSAL`: a proposed time with an accept. */
export const PROPOSAL_WITH_ACCEPT_REFUSAL = "A new time is proposed with tentative or decline, not with accept";

/** fixture.rs's `SILENT_PROPOSAL_REFUSAL`: a proposed time the organizer would not be told of. */
export const SILENT_PROPOSAL_REFUSAL =
  "A proposed time goes to the organizer, so it needs send_response; drop the proposal to answer without telling them";

/** fixture.rs's `SILENT_COMMENT_REFUSAL`: a comment on an answer the organizer would not be told of. */
export const SILENT_COMMENT_REFUSAL =
  "A comment goes to the organizer, so it needs send_response; drop the comment to answer without telling them";

/** fixture.rs's `IMIP_PROPOSAL_REFUSAL`: a proposed time on an invitation mail's event. */
export const IMIP_PROPOSAL_REFUSAL =
  "mp cannot propose a new time by mail yet (no iCalendar COUNTER); answer tentative or decline with a comment naming the time you suggest";

/** fixture.rs's `IMIP_SILENT_REFUSAL`: `send_response: false` on an invitation mail's event. */
export const IMIP_SILENT_REFUSAL =
  "send_response: false needs a calendar backend: an invitation mail is answered by the reply mail itself, and without one nothing would record the answer";

/** Whether `e` overlaps the half-open range: a timed one by its instants, an all-day one by its dates in the range's own offset. */
function overlaps(e: CalendarEvent, start: string, end: string): boolean {
  if (e.time.kind === "timed") return Date.parse(e.time.start) < Date.parse(end) && Date.parse(e.time.end) > Date.parse(start);
  return e.time.start < end.slice(0, 10) && e.time.end > start.slice(0, 10);
}

/** fixture.rs's `calendar.view`: the visible calendars' events overlapping the range, in start order. */
function calendarViewOf(start: string, end: string, zone: string | null) {
  const visible = (e: CalendarEvent) => mock.calendars.some((c) => c.account === e.account && c.id === e.calendar && c.visible);
  const key = (e: CalendarEvent) => e.time.start;
  const events = clone(mock.events.filter((e) => visible(e) && overlaps(e, start, end))).sort((a, b) => (key(a) < key(b) ? -1 : key(a) > key(b) ? 1 : 0));
  const utc = (s: string) => new Date(s).toISOString().replace(".000Z", "Z");
  return {
    range: { start: utc(start), end: utc(end) },
    zone: zone ?? "Europe/Berlin",
    window: { start: "2099-09-14T00:00:00Z", end: "2100-10-14T00:00:00Z" },
    events,
  };
}

/** The fixture accounts' own address, fixture.rs's `FIXTURE_OWN_ADDRESS`. */
export const FIXTURE_OWN_ADDRESS = "me@example.com";
/** A colleague with free/busy, fixture.rs's `FIXTURE_COLLEAGUE`: busy 10:00 to 11:00 and tentative 15:00 to 16:00 after the range's start. */
export const FIXTURE_COLLEAGUE = "robin@example.com";
/** fixture.rs's `FIXTURE_NO_FREE_BUSY`. */
export const FIXTURE_NO_FREE_BUSY = "Proxy web request failed (5016)";

const DIGIT: Record<string, string> = { free: "0", tentative: "1", busy: "2", oof: "3", "working-elsewhere": "4" };
const WEIGHT: Record<string, number> = { "0": 0, "?": 1, "4": 2, "1": 3, "2": 4, "3": 5 };

/**
 * fixture.rs's `calendar.freebusy`: the account's own timed events, the
 * colleague's two blocks, a room free, any other address without free/busy;
 * an account whose calendars lack `free-busy` is refused.
 */
function freeBusyOf(cmd: string, params: CalendarFreeBusyParams): CalendarFreeBusyResult {
  const account = params.account;
  knownAccount(cmd, account);
  if (!mock.calendars.some((c) => c.account === account && c.features.includes("free-busy"))) {
    throw {
      kind: "protocol",
      code: -32602,
      message: `${account} has no calendar backend, so there is no server to ask for free/busy; free/busy needs an account whose calendar mp reads from the server`,
    };
  }
  const day = /^\d{4}-\d{2}-\d{2}$/;
  const bound = (raw: string, end: boolean) => {
    if (!day.test(raw)) return new Date(raw).getTime();
    const midnight = new Date(`${raw}T00:00`);
    if (end) midnight.setDate(midnight.getDate() + 1);
    return midnight.getTime();
  };
  const start = bound(params.start, false);
  const end = bound(params.end, true);
  const interval = params.interval_minutes ?? 30;
  const iso = (ms: number) => new Date(ms).toISOString().replace(".000Z", "Z");
  const slots = Math.ceil((end - start) / (interval * 60000));
  const own = FIXTURE_OWN_ADDRESS;
  const addresses = [own, ...params.addresses.map((a) => a.trim()).filter(Boolean)].filter(
    (a, i, all) => all.findIndex((b) => b.toLowerCase() === a.toLowerCase()) === i,
  );
  const items = (address: string): CalendarScheduleItem[] | null => {
    const lower = address.toLowerCase();
    if (lower === own) {
      return mock.events
        .filter((e) => e.account === account && e.time.kind === "timed" && !e.cancelled && e.show_as !== "free")
        .map((e) => ({ start: e.time.start, end: e.time.end, status: e.show_as, subject: e.summary }))
        .filter((i) => Date.parse(i.end) > start && Date.parse(i.start) < end);
    }
    if (lower === FIXTURE_COLLEAGUE) {
      const hours = (n: number) => iso(start + n * 3600000);
      return [
        { start: hours(10), end: hours(11), status: "busy" },
        { start: hours(15), end: hours(16), status: "tentative" },
      ];
    }
    return lower.startsWith("room") ? [] : null;
  };
  const view = (blocks: CalendarScheduleItem[]) =>
    Array.from({ length: slots }, (_, n) => {
      const from = start + n * interval * 60000;
      const to = Math.min(from + interval * 60000, end);
      return blocks
        .filter((b) => Date.parse(b.start) < to && Date.parse(b.end) > from)
        .map((b) => DIGIT[b.status] ?? "?")
        .reduce((heaviest, d) => (WEIGHT[d] > WEIGHT[heaviest] ? d : heaviest), "0");
    }).join("");
  return {
    account,
    start: iso(start),
    end: iso(end),
    interval_minutes: interval,
    schedules: addresses.map((address) => {
      const blocks = items(address);
      if (blocks === null) return { address, view: "", items: [], error: FIXTURE_NO_FREE_BUSY };
      return { address, view: view(blocks), items: blocks };
    }),
  };
}

/** The agenda row `invite_update` and `invite_cancel` change, as fixture.rs's `INVITE_ROW`. */
export const INVITE_ROW = 1008;

/**
 * fixture.rs's `invite_update` and `invite_cancel`: row 1008 of `work`'s
 * agenda changes in place, the email that carried the change lands at the
 * top of `work`'s inbox, and `state.invalidate` of `mailbox:work/inbox` says so.
 */
export function simulateInvite(cancel: boolean): void {
  const e = mock.calendar.work.find((x) => x.row_id === INVITE_ROW)!;
  // The calendar's event of the invitation follows, as `calendar.view` folds the mails.
  const server = mock.events.find((x) => x.account === "work" && x.id === `imip:${INVITE_ROW}`);
  if (cancel) {
    e.cancelled = true;
    e.event.cancelled = true;
    if (server) server.cancelled = true;
  } else {
    e.event.sequence += 1;
    const day = String(Math.min(14 + e.event.sequence, 28)).padStart(2, "0");
    if (server) server.time = { kind: "timed", start: `2099-10-${day}T08:00:00Z`, end: `2099-10-${day}T09:00:00Z`, zone: "UTC" };
    e.event.start = `2099-10-${day}T10:00:00+02:00`;
    e.event.end = `2099-10-${day}T11:00:00+02:00`;
    e.start_sort = `2099-10-${day}T08:00:00`;
    e.end_sort = `2099-10-${day}T09:00:00`;
    e.start_display = `2099-10-${day} 10:00`;
  }
  const id = Math.max(...Object.values(mock.rows).flatMap((b) => Object.values(b).flatMap((rs) => rs.map((r) => r.id)))) + 1;
  const tag = cancel ? "invite-cancel" : "invite-update";
  const subject = `${cancel ? "Cancelled" : "Updated invitation"}: ${e.event.summary}`;
  mock.ics[String(id)] = `BEGIN:VCALENDAR\r\nMETHOD:${cancel ? "CANCEL" : "REQUEST"}\r\nEND:VCALENDAR\r\n`;
  mock.invites[String(id)] = { ...clone(e.event), method: cancel ? "CANCEL" : "REQUEST" };
  const row = {
    id,
    uid: id,
    message_id: `<${tag}-${id}@fixture.example>`,
    from: "Calendar <calendar@example.com>",
    to: "me@example.com",
    cc: null,
    reply_to: null,
    bcc: null,
    subject,
    date_sort: "2026-09-30T12:00:00",
    date_display: "Wed, 30 Sep 2026 12:00:00 +0200",
    flags: { seen: false, answered: false, forwarded: false, flagged: false },
    has_attachments: true,
    is_invite: true,
    selector: `mp://work/inbox/${tag}-${id}@fixture.example`,
    body: `${subject}.`,
    attachments: [{ name: "invite.ics", size: 400 }],
  } as unknown as FixtureRow;
  mock.rows.work.inbox.unshift(row);
  emitEnvelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } });
}

const expandHome = (p: string) => (p === "~" ? MOCK_HOME : p.startsWith("~/") ? `${MOCK_HOME}/${p.slice(2)}` : p);

/**
 * Where the send path finds a draft's attachment entry, as
 * `mp_core::draft::resolve_attachment_entry` resolves it: trimmed, `~`
 * against the home, a relative entry beside the draft file; null for an
 * entry empty after trimming, which names no file (PERSO-215).
 */
function resolveEntry(entry: string, draftPath: string): string | null {
  const typed = entry.trim();
  if (!typed) return null;
  const path = expandHome(typed);
  return path.startsWith("/") ? path : `${draftPath.slice(0, draftPath.lastIndexOf("/"))}/${path}`;
}

/**
 * The regular files directly inside `dir` among the mock's files, sorted and
 * dotfiles skipped, as `mp_core::draft::attachment_entry_files` expands a
 * folder; a folder is a path some mock file lies under.
 */
function folderFiles(dir: string): string[] {
  const prefix = `${dir}/`;
  return [...mock.files]
    .filter((f) => f.startsWith(prefix) && !f.slice(prefix.length).includes("/") && !f.slice(prefix.length).startsWith("."))
    .sort();
}

const isFolder = (path: string) => [...mock.files].some((f) => f.startsWith(`${path}/`));

/** A draft's attachments as `draft_attachments` answers them, `mp_core::draft::list_attachment_entry`'s reading. */
function draftAttachmentsOf(account: string, id: string) {
  const d = findDraft("draft.path", account, id);
  const entries = mock.draftAttachments[`${account}/${id}`] ?? [];
  return {
    account,
    id,
    path: d.path,
    attachments: entries.map((entry, index) => {
      const path = resolveEntry(entry, d.path);
      const folder = path !== null && isFolder(path);
      const file = path !== null && mock.files.has(path);
      const files = folder ? folderFiles(path) : file ? [path] : [];
      return { index, entry, path: path ?? "", exists: folder || file, folder, files };
    }),
  };
}

/** The `_1` rule of `mp_core::parse::save_attachment`. */
function saveName(dir: string, name: string): string {
  const taken = (mock.savedIn[dir] ??= []);
  const dot = name.lastIndexOf(".");
  const [stem, ext] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ""];
  let candidate = name;
  for (let n = 1; taken.includes(candidate); n++) candidate = `${stem}_${n}${ext}`;
  taken.push(candidate);
  return `${dir}/${candidate}`;
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** `mp_core::parse::eml_name` over the fixture's rows: `<YYYY-MM-DD>_<subject>.eml`, the day the `Date:` header's own. */
function emlName(subject: string, date: string | null): string {
  const stem =
    subject
      .replace(/[/\\]/g, "-")
      .replace(/[:*?"<>|]/g, "")
      .split(/\s+/)
      .filter(Boolean)
      .join(" ")
      .replace(/^[.\s]+|[.\s]+$/g, "") || "message";
  const m = /(\d{1,2}) ([A-Z][a-z]{2}) (\d{4})/.exec(date ?? "");
  const month = m ? MONTHS.indexOf(m[2]) + 1 : 0;
  if (!m || month === 0) return `${stem}.eml`;
  return `${m[3]}-${String(month).padStart(2, "0")}-${m[1].padStart(2, "0")}_${stem}.eml`;
}

/** Part `part` of a stored row, or the daemon's -32602. */
/** A command's `source`: a stored row, or a server-only hit (PERSO-155). */
type Source = { kind: "row"; row_id: number } | { kind: "hit"; mailbox: string; message_id: string };

/** The one server-only message the fixture's server holds, as the daemon parses its copy. */
const SERVER_ONLY_ID = "<server-only@fixture.example>";
const SERVER_ONLY_PARTS = [{ name: "server-only-notes.txt", size: 31, inline: false }];

/** The parts of `source`: a row's, or the server copy's; any other hit is not on the server. */
function partsOfSource(method: string, account: string, source: Source): { name: string; size: number; inline: boolean }[] {
  if (source.kind === "hit") {
    for (const rows of Object.values(mock.rows[account] ?? {})) {
      const r = rows.find((x) => x.message_id === source.message_id);
      if (r) return (r.attachments ?? []).map((a) => ({ ...a, inline: a.inline ?? false }));
    }
    if (source.message_id !== SERVER_ONLY_ID) {
      throw { kind: "protocol", message: `${method}: the server no longer has ${source.message_id}`, code: -32603 };
    }
    return SERVER_ONLY_PARTS;
  }
  const hit = findRow(account, source.row_id);
  if (!hit) throw refusedRow(method, `no message has row_id ${source.row_id}`);
  return (hit[1].attachments ?? []).map((a) => ({ ...a, inline: a.inline ?? false }));
}

/** Part `part` of `source`, by name. */
function partOfSource(method: string, account: string, source: Source, part: number): string {
  const parts = partsOfSource(method, account, source);
  if (part >= parts.length) throw refusedRow(method, `the message has ${parts.length} attachments, no part ${part}`);
  return parts[part].name;
}

/** The read-only view's file name; a row the store lost is `MESSAGE_GONE`, a hit off the server a refusal. */
function markdownName(account: string, source: Source): string {
  if (source.kind === "hit") {
    partsOfSource("message.materialise_markdown", account, source);
    return "server-only-match.md";
  }
  if (!findRow(account, source.row_id)) throw { kind: "not_found", message: MESSAGE_GONE, code: null };
  return `message-${source.row_id}.md`;
}

/** The hold the mock arms for a send, 20 s as the daemon's default window. */
function armSendHold(operation_id: string, account: string, d: DraftEntry): HoldStatus {
  const hold: HoldStatus = {
    operation_id,
    account,
    draft_id: d.id,
    subject: d.subject ?? "",
    hold_secs: 20,
    remaining_secs: 20,
    fires_at: "2026-09-30T12:00:20Z",
    origin: "gui",
  };
  mock.holds.push(hold);
  emitEnvelope("send.hold_started", hold);
  return hold;
}

/** `send_draft` as the Rust layer runs it: validate, approve a `draft` status, then `send.draft`. */
function sendDraft(account: string, id: string): unknown {
  knownAccount("send_draft", account);
  const invalid = invalidDraft(account, id);
  if (invalid) throw { ...draftInvalidError("draft.approve", invalid), invalid };
  const d = findDraft("draft.approve", account, id);
  const error = draftPreview(account, id).error;
  if (error) throw { kind: "protocol", code: null, message: `${d.selector} does not validate: ${error}` };
  const approved = d.status !== "approved";
  if (approved) {
    d.status = "approved";
    draftChanged(account, d);
  }
  const operation_id = `fixture-send-${mock.nextSend++}`;
  if (mock.sendHeld) armSendHold(operation_id, account, d);
  return { operation_id, held: mock.sendHeld, approved };
}

/** Push a daemon event on the channel, as the fixture publishes it. */
export function emitEnvelope(kind: string, payload: unknown): void {
  const instance_id = mock.connection.state === "connected" ? mock.connection.instance_id : "fixture-instance-1";
  emit({ type: "event", event: { instance_id, revision: ++mock.revision, kind, payload } });
}

export function emit(event: GuiEvent): void {
  mock.callObserver?.event?.(event.type);
  mock.channel?.onmessage(event);
}

export function emitMenu(id: string): void {
  emitAppEvent("menu", id);
}


/** A fixture row as `message.list` sends it: listed headers are "" when absent. */
/** What `search_local` rejects a `to:` or `cc:` query with, the daemon's words (fixture.rs). */
export const LOCAL_REFUSAL =
  "message.search: the daemon refused the call: to: and cc: are not indexed by --local; drop --local to search them server-side (-32602)";

/**
 * `mp_core::search::parse`'s refusal of a field with no value, such as
 * `from: borrmann` with a space after the colon: three lines, the caret
 * under the field. Null when no field is left empty.
 */
export function emptyFieldRefusal(query: string): string | null {
  const m = /(?:^|[\s(])((from|to|cc|subject|body|text|filename|in|message-id):)(?=\s|$)/i.exec(query);
  if (!m) return null;
  const at = m.index + m[0].length - m[1].length;
  return `invalid search query: ${m[2].toLowerCase()}: needs a value\n  ${query}\n  ${" ".repeat(at)}^`;
}

/** What `search_local` rejects an unparseable query with, the daemon's frame around the parser's lines. */
export function parseRefusal(query: string): string | null {
  const why = emptyFieldRefusal(query);
  return why === null ? null : `message.search: the daemon refused the call: ${why} (-32602)`;
}

/**
 * `search_query` as commands.rs's `search_plan` answers it, for the shapes
 * the tests type: the fields as flags around the keywords, an Advanced line
 * that takes over, a bad date or a field with no value refused, and `to:`,
 * `cc:` and `message-id:` the store's index cannot answer. The
 * real lowering is mp-core's, tested on the Rust side.
 */
export function searchPlan(form: SearchForm): SearchPlan {
  const t = (v: string) => v.trim();
  const advanced = t(form.advanced);
  const unparsed = emptyFieldRefusal(advanced || t(form.keywords));
  if (unparsed !== null) return { kind: "invalid", message: unparsed };
  let parts: string[];
  if (advanced) {
    parts = [advanced];
  } else {
    for (const [name, value] of [["after", form.after], ["before", form.before]] as const) {
      if (t(value) && !/^\d{4}-\d{2}-\d{2}$/.test(t(value))) {
        return { kind: "invalid", message: `--${name} expects a date as YYYY-MM-DD, got '${t(value)}'` };
      }
    }
    const fields = ["from", "to", "subject"] as const;
    parts = [
      ...fields.filter((f) => t(form[f])).map((f) => `${f}:"${t(form[f])}"`),
      ...(t(form.keywords) ? [t(form.keywords)] : []),
      ...(t(form.after) ? [`after:"${t(form.after)}"`] : []),
      ...(t(form.before) ? [`before:"${t(form.before)}"`] : []),
      ...(form.attachment ? ["has:attachment"] : []),
    ];
    if (parts.length === 0) return { kind: "blank" };
  }
  const query = parts.join(" ");
  const inMailbox = /(?:^|\s)in:"?([^"\s]+)"?/.exec(query)?.[1] ?? null;
  return { kind: "query", query, local: !/(?:^|[\s(])(to|cc|message-id):/i.test(query), in_mailbox: inMailbox };
}

function strip(row: FixtureRow): MessageListRow {
  const { body: _b, attachments: _a, ...wire } = row;
  return {
    ...wire,
    from: wire.from ?? "",
    to: wire.to ?? "",
    subject: wire.subject ?? "",
    date_sort: wire.date_sort ?? "",
    date_display: wire.date_display ?? "",
  };
}

function findRow(account: string, rowId: number): [string, FixtureRow] | null {
  for (const [mailbox, rows] of Object.entries(mock.rows[account] ?? {})) {
    const row = rows.find((r) => r.id + mock.rowShift === rowId);
    if (row) return [mailbox, row];
  }
  return null;
}

export function mailboxListing(account: string): MailboxListing {
  const snap = mock.bootstrap.snapshot;
  const rows = snap.mailboxes[account] ?? [];
  const mailboxes = rows.map((m) => {
    const msgs = mock.rows[account]?.[m.slug] ?? [];
    // The daemon's `draft_count`: the drafts that parse and the files that do not.
    const listing = mock.drafts[account];
    const total = m.role === "drafts" ? (listing ? listing.drafts.length + listing.skipped.length : 0) : msgs.length;
    const unread = m.role === "drafts" ? 0 : msgs.filter((r) => !r.flags.seen).length;
    // A seed that predates ticket 0141 names no server and no policy.
    const server = m.server ?? (m.role === "drafts" ? null : m.label);
    const policy = m.policy ?? "sync";
    return { slug: m.slug, label: m.label, role: m.role, kind: kindOfRole(m.role), server, policy, total, unread, badge: total };
  });
  const a = snap.accounts.find((x) => x.name === account);
  // The account's totals count received mail: its `sync` mailboxes (ticket 0141).
  const received = mailboxes.filter((m) => m.policy === "sync");
  return {
    account,
    mailboxes,
    total: received.reduce((n, m) => n + m.total, 0),
    unread: received.reduce((n, m) => n + m.unread, 0),
    runtime_state: a?.state ?? "opening",
    sync_health: a?.sync_health.state ?? "unknown",
  };
}

// The conversations, as src-tauri/src/fixture/conversations.rs folds them
// (ticket 0142): every message its own conversation, but the canned offsite thread.

/** The `thread_id` of the fixture's one conversation of several messages. */
export const CANNED_THREAD = "<team-offsite-in-october-1007@fixture.example>";
const CANNED_MEMBERS = [
  "<team-offsite-in-october-1007@fixture.example>",
  "<draft-agenda-for-the-off-1010@fixture.example>",
  "<re-team-offsite-in-octob-1000@fixture.example>",
];
/** The draft that answers the canned thread. */
export const CANNED_DRAFT = { account: "work", id: "offsite-note" };

const threadOf = (r: FixtureRow) => mock.threads[r.message_id] ?? (CANNED_MEMBERS.includes(r.message_id) ? CANNED_THREAD : r.message_id);
const addressOf = (from: string) => senderAddress(from).toLowerCase();
/** The fixture account's own address, `FIXTURE_FROM` in src-tauri/src/fixture.rs, which decides a member's `own`. */
const FIXTURE_ADDRESS = "me@example.com";

/** The drafts that join a conversation: the canned one while it is listed and not sent. */
function conversationDrafts(account: string): { id: string; date: string; thread_id: string; path: string }[] {
  if (account !== CANNED_DRAFT.account) return [];
  return (mock.drafts[account]?.drafts ?? [])
    .filter((d) => d.id === CANNED_DRAFT.id && d.status !== "sent")
    .map((d) => ({ id: d.id, date: d.date ?? "", thread_id: CANNED_THREAD, path: d.path }));
}

/** Every row of the account, with its mailbox and its wire shape. */
function accountRows(account: string): { mailbox: string; row: MessageListRow }[] {
  return Object.entries(mock.rows[account] ?? {}).flatMap(([mailbox, rows]) =>
    mailbox === "drafts" ? [] : rows.map((r) => ({ mailbox, row: noted(account, { ...strip(r), id: r.id + mock.rowShift }) })),
  );
}

/** `message.list_conversations`, collected. */
export function conversationListing(account: string, mailbox: string): Extract<MessageList, { kind: "conversations" }> {
  const byThread = new Map<string, { mailbox: string; row: MessageListRow }[]>();
  for (const m of accountRows(account)) {
    const tid = threadOf(m.row as FixtureRow);
    byThread.set(tid, [...(byThread.get(tid) ?? []), m]);
  }
  const drafted = new Set(conversationDrafts(account).map((d) => d.thread_id));
  const newest = (a: MessageListRow, b: MessageListRow) => (b.date_sort < a.date_sort ? -1 : b.date_sort > a.date_sort ? 1 : b.id - a.id);
  const rows = [...byThread.entries()].flatMap(([thread_id, members]) => {
    members.sort((a, b) => newest(a.row, b.row));
    const here = members.filter((m) => m.mailbox === mailbox).map((m) => m.row);
    if (here.length === 0) return [];
    const seen = new Set<string>();
    const participants = members.filter((m) => !seen.has(addressOf(m.row.from)) && !!seen.add(addressOf(m.row.from))).slice(0, 5).map((m) => m.row.from);
    const note = pressing(members.map((m) => m.row.note));
    return [
      {
        ...(note ? { note } : {}),
        count: new Set(members.map((m) => m.row.message_id)).size,
        date_display: members[0].row.date_display,
        date_sort: members[0].row.date_sort,
        flagged: here.some((r) => r.flags.flagged),
        has_attachments: members.some((m) => m.row.has_attachments),
        has_draft: drafted.has(thread_id),
        latest: here[0],
        mailboxes: [...new Set(members.map((m) => m.mailbox))].sort(),
        member_ids: here.map((r) => r.id),
        // The listing's sort key, which every row of a daemon of the conversation patch carries.
        ord: [stampOf(members[0].row), here[0].id] as [number, number],
        participants,
        thread_id,
        unread: new Set(here.filter((r) => !r.flags.seen).map((r) => r.message_id)).size,
      },
    ];
  });
  rows.sort((a, b) => (b.date_sort < a.date_sort ? -1 : b.date_sort > a.date_sort ? 1 : b.latest.id - a.latest.id));
  return { kind: "conversations", account, mailbox, total: rows.length, rows };
}

/** `message.thread` with `prefer_mailbox` and `include_drafts`. */
export function threadListing(account: string, rowId: number, prefer: string): ThreadListing | null {
  const all = accountRows(account);
  const addressed = all.find((m) => m.row.id === rowId);
  if (!addressed) return null;
  const tid = threadOf(addressed.row as FixtureRow);
  const members = all
    .filter((m) => threadOf(m.row as FixtureRow) === tid)
    .sort((a, b) => (a.row.date_sort < b.row.date_sort ? -1 : a.row.date_sort > b.row.date_sort ? 1 : a.row.id - b.row.id));
  const kept: { mailbox: string; row: MessageListRow }[] = [];
  for (const m of members) {
    const at = kept.findIndex((k) => k.row.message_id === m.row.message_id);
    if (at < 0) kept.push(m);
    else if (m.mailbox === prefer && kept[at].mailbox !== prefer) kept[at] = m;
  }
  const messages: { date: string; m: ThreadMessage }[] = kept.map(({ mailbox, row }) => ({
    date: row.date_sort,
    m: {
      id: row.id,
      mailbox,
      message_id: row.message_id,
      from: row.from,
      own: addressOf(row.from) === FIXTURE_ADDRESS || mailbox === "sent",
      date_display: row.date_display,
      flags: row.flags,
      has_attachments: row.has_attachments,
      current: row.message_id === addressed.row.message_id,
      selector: row.selector,
      ...(row.note ? { note: row.note } : {}),
    },
  }));
  for (const d of conversationDrafts(account).filter((x) => x.thread_id === tid)) {
    const m: ThreadMessage = {
      id: 0,
      mailbox: "drafts",
      message_id: "",
      from: `Me <${FIXTURE_ADDRESS}>`,
      own: true,
      date_display: d.date,
      flags: { seen: false, answered: false, forwarded: false, flagged: false },
      has_attachments: false,
      current: false,
      draft_id: d.id,
      selector: `mp://${account}/drafts/${d.id}`,
      path: d.path,
    };
    const draftNote = mock.notes.stateOf(account, null, d.id);
    if (draftNote) m.note = draftNote;
    const at = messages.findIndex((x) => x.date > d.date);
    messages.splice(at < 0 ? messages.length : at, 0, { date: d.date, m });
  }
  return { account, thread_id: tid, subject: addressed.row.subject, messages: messages.map((x) => x.m) };
}

/** A refusal about one row, as the Rust layer maps the daemon's -32602. */
function refusedRow(method: string, why: string): GuiError {
  return { kind: "not_found", message: `${method}: the daemon refused the call: ${why} (-32602)`, code: -32602 };
}

/** An unknown account fails the whole command, as `account_unknown` does. */
function knownAccount(cmd: string, account: string): void {
  if (!mock.bootstrap.snapshot.accounts.some((a) => a.name === account)) {
    throw { kind: "not_found", message: `${cmd}: the daemon refused the call: account_unknown: ${account} (-32005)`, code: -32005 };
  }
}

/** Where the mock keeps a signature's file. */
export const signaturePath = (name: string): string => `/fixture/signatures/${name}.md`;

function signatureListing(account: string) {
  return { account, names: Object.keys(mock.signatures.signatures).sort(), default: mock.signatures.defaults[account] ?? null };
}

/** A refusal of `mp_core::signatures`, as the Rust layer hands it over. */
function signatureRefusal(message: string): GuiError {
  return message.startsWith("no signature named") ? { kind: "not_found", message, code: null } : { kind: "protocol", message, code: null };
}

/** `mp_core::signatures::validate_name`, its sentences. */
function signatureName(name: string): string {
  if (name === "") throw signatureRefusal("a signature name cannot be empty");
  if (name.length > 64) throw signatureRefusal(`signature name '${name}' is longer than 64 characters`);
  if (name !== name.trim()) throw signatureRefusal(`signature name '${name}' has leading or trailing whitespace`);
  if (name.startsWith(".")) throw signatureRefusal(`signature name '${name}' cannot start with a dot`);
  if (name.includes("..")) throw signatureRefusal(`signature name '${name}' cannot contain '..'`);
  if (/[/\\]/.test(name)) throw signatureRefusal(`signature name '${name}' cannot contain a path separator`);
  const bad = [...name].find((c) => !/[A-Za-z0-9._ -]/.test(c));
  if (bad) throw signatureRefusal(`signature name '${name}' contains '${bad}'; use letters, digits, '-', '_', '.' or spaces`);
  return name;
}

function signatureKnown(name: string): void {
  if (!(name in mock.signatures.signatures)) throw signatureRefusal(`no signature named '${name}'`);
}

function retargetDefaults(old: string, name: string | null): void {
  for (const [account, current] of Object.entries(mock.signatures.defaults)) {
    if (current !== old) continue;
    if (name === null) delete mock.signatures.defaults[account];
    else mock.signatures.defaults[account] = name;
  }
}

/** fixture.rs's `SIGNATURE_EDIT_LINE`. */
export const SIGNATURE_EDIT_LINE = "Edited behind the fixture's back.";

/** fixture.rs's `signature_changed`: another window edited `work`, and the watcher says so. */
/**
 * The first timed server event's reminder fell due, presented by this app,
 * as fixture.rs's `reminder` simulation and the daemon's `calendar.reminder` say it.
 */
export function simulateReminder(): CalendarReminder {
  const e = mock.events.find((x) => x.time.kind === "timed")!;
  const reminder: CalendarReminder = {
    account: e.account,
    event: e.id,
    summary: e.summary,
    start: e.time.start,
    all_day: false,
    ...(e.location ? { location: e.location } : {}),
    minutes_before: e.reminder ?? 15,
    presenter: "gui",
    presenter_connection: 1,
  };
  mock.reminders = [...mock.reminders.filter((r) => !(r.account === reminder.account && r.event === reminder.event)), reminder];
  emitEnvelope("calendar.reminder", reminder);
  return reminder;
}

/**
 * A save broke the frontmatter of draft `id`: the listing skips its file, as
 * the daemon's watcher does. The watcher announces an unparseable file by its
 * stem, so a draft whose `id:` was another name is removed under that name
 * first (`state.remove`), then reported invalid under the stem.
 */
export function simulateDraftInvalid(account: string, id: string, error: string): void {
  breakDraft(account, id, error)();
}

/**
 * `simulateDraftInvalid` before the watcher reacts: the listing already
 * skips the file and no longer knows `id`, and the returned function sends
 * the watcher's events, so a test can close the editor in between.
 */
export function breakDraft(account: string, id: string, error: string): () => void {
  const listing = draftsOf(account);
  const at = listing.drafts.findIndex((d) => d.id === id);
  if (at < 0) throw new Error(`no fixture draft ${account}/${id}`);
  const [gone] = listing.drafts.splice(at, 1);
  // The daemon lists its skipped files by path (`store::drafts::scan`).
  listing.skipped.push({ path: gone.path, error });
  listing.skipped.sort((x, y) => (x.path < y.path ? -1 : x.path > y.path ? 1 : 0));
  const stem = stemOf(gone.path);
  return () => {
    if (stem !== id) emitEnvelope("state.remove", { resource: `draft:${account}/${id}` });
    emitEnvelope("draft.invalid", { account, id: stem, path: gone.path, diagnostics: [{ line: null, message: error }] });
  };
}

export function simulateSignatureChanged(): void {
  mock.signatures.signatures.work = `${mock.signatures.signatures.work.replace(/\n+$/, "")}\n${SIGNATURE_EDIT_LINE}`;
  emitEnvelope("signature.changed", { name: "work", path: signaturePath("work") });
}

// ---------------------------------------------------------------------------
// The blocked senders (PERSO-261), as the daemon keeps them: one list for
// every account. fixture.rs answers the same for the fixture's accounts,
// none of which has a Junk folder, so each is in `skipped`; a test that gives
// an account a mailbox of the `junk` role gets its Inbox mail moved there, as
// the daemon moves it. The configuration's own address, `me@example.com`,
// and its domain are refused as the daemon refuses them.
// ---------------------------------------------------------------------------

/** The daemon's `mp_core::blocklist::normalize`: the entry as the list holds it, or its refusal as a `protocol` error. */
function blockedEntry(raw: string): string {
  const why = entryRefusal(raw);
  if (why) {
    throw {
      kind: "protocol",
      message: `'${raw.trim()}' is not a sender to block: ${why}; give a full address (spam@example.com) or a domain (@example.com)`,
      code: null,
    } satisfies GuiError;
  }
  return raw.trim().toLowerCase();
}

/** The daemon's `senders::matches` for one entry: a mailbox address of `from` is it, or is at its domain. */
function blockedBy(entry: string, from: string): boolean {
  return mailboxAddresses(from).some((a) => {
    const address = comparableAddress(a);
    const at = address.lastIndexOf("@");
    if (at < 0) return false;
    return entry.startsWith("@") ? address.slice(at + 1) === entry.slice(1) : address === entry;
  });
}

/**
 * The daemon's `mp_core::blocklist::checked` past `normalize`: an entry that
 * is one of the configuration's own addresses, or the domain of one, refused
 * as a `protocol` error with the daemon's sentence.
 */
function refuseOwnMail(entry: string): void {
  const own = ownMail(entry, ownAddresses(mock.config.accounts));
  if (!own) return;
  const message = entry.startsWith("@")
    ? `'${entry}' is the domain of your own address ${own}; blocking it would move your own mail to Junk`
    : `'${entry}' is one of your own addresses; blocking it would move your own mail to Junk`;
  throw { kind: "protocol", message, code: null } satisfies GuiError;
}

/** `sender_block`: the entry added, and each account's Inbox mail from it moved to its Junk folder. */
function blockSender(raw: string): SenderBlocked {
  const entry = blockedEntry(raw);
  refuseOwnMail(entry);
  const added = !mock.blocked.includes(entry);
  if (added) mock.blocked = [...mock.blocked, entry].sort();
  const moved: SenderBlocked["moved"] = [];
  const skipped: SenderBlocked["skipped"] = [];
  for (const { name: account } of mock.bootstrap.snapshot.accounts) {
    const boxes = mock.bootstrap.snapshot.mailboxes[account] ?? [];
    const junk = boxes.find((m) => m.role === "junk")?.slug;
    const inbox = boxes.find((m) => m.role === "inbox")?.slug;
    if (!junk) {
      skipped.push({ account, reason: `${account} has no Junk folder; its Inbox keeps the sender's mail` });
      continue;
    }
    const rows = (inbox && mock.rows[account]?.[inbox]) || [];
    const leaving = rows.filter((r) => blockedBy(entry, r.from ?? ""));
    if (leaving.length === 0 || !inbox) continue;
    mock.rows[account][inbox] = rows.filter((r) => !leaving.includes(r));
    const target = (mock.rows[account][junk] ??= []);
    for (const r of leaving) target.unshift({ ...r, selector: `mp://${account}/${junk}/${r.message_id.replace(/^<|>$/g, "")}` });
    moved.push({ account, mailbox: junk, count: leaving.length });
    for (const slug of [inbox, junk]) emitEnvelope("state.invalidate", { resource: `mailbox:${account}/${slug}`, scope: { query: "counts" } });
  }
  if (added) emitEnvelope("sender.blocklist_changed", { entries: mock.blocked });
  return { entry, added, entries: [...mock.blocked], moved, skipped };
}

/** `sender_unblock`: the entry removed; nothing moves back. */
function unblockSender(raw: string): SenderUnblocked {
  const entry = raw.trim().toLowerCase();
  const removed = mock.blocked.includes(entry);
  if (removed) {
    mock.blocked = mock.blocked.filter((e) => e !== entry);
    emitEnvelope("sender.blocklist_changed", { entries: mock.blocked });
  }
  return { entry, removed, entries: [...mock.blocked] };
}

// ---------------------------------------------------------------------------
// The notes on mail (PERSO-315), as fixture.rs keeps them: a selector names
// the row of its account whose Message-ID is its key, the copy in its mailbox
// first, or the draft of its account with that id; a listing row carries the
// state of the note on its message or draft.
// ---------------------------------------------------------------------------

const bareId = (id: string) => id.replace(/^</, "").replace(/>$/, "");

/** The row of `account` whose Message-ID is `key`, the copy in `mailbox` first. */
function rowByKey(account: string, mailbox: string | null, key: string): FixtureRow | null {
  const boxes = mock.rows[account] ?? {};
  const match = (r: FixtureRow) => bareId(r.message_id) === key;
  return (mailbox ? boxes[mailbox]?.find(match) : undefined) ?? Object.values(boxes).flat().find(match) ?? null;
}

const noteWorld: NoteWorld = {
  target(account, selector): NoteTarget {
    const key = keyOf(selector, account);
    if (key.draft_id !== undefined) {
      const d = mock.drafts[key.account]?.drafts.find((x) => x.id === key.draft_id);
      if (!d) throw noteRefusal(`no draft matches ${selector}`);
      return { account: key.account, selector: d.selector, draft_id: d.id, from: `Me <${FIXTURE_ADDRESS}>`, to: d.to ?? "", subject: d.subject ?? "" };
    }
    const mailbox = selector.startsWith("mp://") ? (selector.slice(5).split("/")[1] ?? null) : (selector.split("/")[0] ?? null);
    const row = rowByKey(key.account, mailbox, key.message_id ?? "");
    if (!row) throw noteRefusal(`no message matches ${selector}`);
    return { account: key.account, selector: row.selector, message_id: key.message_id, from: row.from ?? "", to: row.to ?? "", subject: row.subject ?? "" };
  },
  locate(note: Note): string | null {
    if (note.draft_id !== undefined) return mock.drafts[note.account]?.drafts.find((d) => d.id === note.draft_id)?.selector ?? null;
    const hinted = note.selector?.slice(5).split("/")[1] ?? null;
    return rowByKey(note.account, hinted, note.message_id ?? "")?.selector ?? null;
  },
  knows: (account) => mock.bootstrap.snapshot.accounts.some((a) => a.name === account),
};

/** `row` with the state of the note on its message, as a listing carries it. */
function noted<R extends { message_id: string; note?: NoteState }>(account: string, row: R): R {
  const note = mock.notes.stateOf(account, row.message_id, null);
  const { note: _old, ...rest } = row;
  return (note ? { ...rest, note } : rest) as R;
}

/** The most pressing of `states`: open, then handed off, then done (`NoteState::urgency`). */
function pressing(states: (NoteState | undefined)[]): NoteState | undefined {
  for (const s of ["open", "handed_off", "done"] as const) if (states.includes(s)) return s;
  return undefined;
}

/** The `note_*` and `agent_*` commands, over `mock.notes` and `mock.agent`; undefined for any other command. */
function noteAnswer(cmd: string, args: Record<string, unknown>): unknown {
  const n = mock.notes;
  switch (cmd) {
    case "note_presets":
      return n.presets();
    case "note_list":
      return n.list(noteWorld);
    case "note_get":
      return n.get(noteWorld, String(args.selector));
    case "note_set":
      return n.set(noteWorld, (args.params ?? {}) as Parameters<NoteBook["set"]>[1]);
    case "note_set_many":
      return n.setMany(noteWorld, args.params as Parameters<NoteBook["setMany"]>[1]);
    case "note_clear":
      return n.clear(noteWorld, String(args.id));
    case "note_clear_done":
      return n.clearDone(noteWorld);
    case "note_export":
    case "note_handoff":
      return n.export(noteWorld, (args.ids as string[] | null | undefined) ?? null, cmd === "note_handoff");
    case "agent_settings":
      return structuredClone(mock.agent);
    case "agent_send":
      if (typeof mock.agentSendAnswer !== "string") throw structuredClone(mock.agentSendAnswer);
      return mock.agentSendAnswer;
    case "agent_paseo":
      mock.paseoRuns.push({ text: String(args.text), date: String(args.date) });
      return "fixture";
    default:
      return undefined;
  }
}

/** Close a note as the agent's `mp notes done` would, emitting `note.changed`. */
export function closeNote(id: string, result: string): Note {
  return mock.notes.done(noteWorld, { id, result });
}

/** One of the five message mutations over `row_ids`, in order, as fixture.rs answers it. */
function mutate(cmd: string, account: string, args: Record<string, unknown>): MutationBatch {
  knownAccount(cmd, account);
  const method = `message.${cmd.slice("message_".length)}`;
  const out: MutationBatch = { done: [], failed: [] };
  const boxes = mock.rows[account];
  for (const rowId of args.row_ids as number[]) {
    const hit = findRow(account, rowId);
    if (!hit) {
      out.failed.push({ row_id: rowId, error: refusedRow(method, `${account} holds no message with row id ${rowId}`) });
      continue;
    }
    const [mailbox, row] = hit;
    const ack: MutationAck = { row_id: rowId, account, id: `${mailbox}/${row.uid}`, selector: row.selector, mailbox };
    let dest: string | null = null;
    if (cmd === "message_archive") dest = "archive";
    if (cmd === "message_move") {
      const wanted = String(args.destination);
      // A store key before a label, as the daemon resolves a destination (#0141).
      const boxes = fixtures.bootstrap.snapshot.mailboxes[account] ?? [];
      dest = (boxes.find((m) => m.slug === wanted) ?? boxes.find((m) => m.label === wanted))?.slug ?? null;
      if (dest === null) {
        out.failed.push({ row_id: rowId, error: refusedRow(method, `'${wanted}' is not a mailbox of ${account}`) });
        continue;
      }
      // The daemon refuses a move into the row's own mailbox (PERSO-235), which the picker over search results can offer.
      if (dest === mailbox) {
        out.failed.push({ row_id: rowId, error: refusedRow(method, `${row.selector} is already in ${mailbox}`) });
        continue;
      }
    }
    const rows = boxes[mailbox];
    if (dest !== null || cmd === "message_delete") rows.splice(rows.indexOf(row), 1);
    if (dest !== null) {
      const selector = `mp://${account}/${dest}/${row.message_id.replace(/^<|>$/g, "")}`;
      (boxes[dest] ??= []).unshift({ ...row, selector });
      ack.moved_to = { mailbox: dest, selector };
    }
    if (cmd === "message_set_flag") {
      row.flags.flagged = Boolean(args.flagged);
      ack.flagged = row.flags.flagged;
    }
    if (cmd === "message_set_read") {
      row.flags.seen = Boolean(args.read);
      ack.read = row.flags.seen;
    }
    out.done.push(ack);
  }
  return out;
}

// ---------------------------------------------------------------------------
// Drafts, as fixture.rs keeps them: every write publishes `draft.changed`, a
// file that does not parse is under `skipped` and is refused with -32010.
// ---------------------------------------------------------------------------

function draftsOf(account: string): DraftListing {
  return (mock.drafts[account] ??= { account, drafts: [], skipped: [], collisions: [] });
}

function draftSelector(account: string, id: string): string {
  return `mp://${account}/drafts/${id}`;
}

function stemOf(path: string): string {
  return (path.split("/").pop() ?? path).replace(/\.md$/, "");
}

/** The `draft.invalid` payload of a file under `skipped`, by its stem. */
function invalidDraft(account: string, id: string): DraftInvalid | null {
  const skip = draftsOf(account).skipped.find((k) => stemOf(k.path) === id);
  return skip ? { account, id, path: skip.path, diagnostics: [{ line: null, message: skip.error }] } : null;
}

function draftInvalidError(method: string, invalid: DraftInvalid): GuiError {
  const why = invalid.diagnostics.map((d) => d.message).join("; ");
  return { kind: "protocol", message: `${method}: the daemon refused the call: ${why} (-32010)`, code: -32010 };
}

function draftChanged(account: string, d: DraftEntry): void {
  emitEnvelope("draft.changed", {
    account,
    id: d.id,
    path: d.path,
    to: d.to,
    subject: d.subject ?? "",
    status: d.status,
    valid: d.valid,
    ready: d.ready,
    version: draftVersion(account, d),
  });
}

/**
 * The content version the daemon hashes the file's bytes into (PERSO-272):
 * here a 32-bit FNV-1a of what the fixture keeps of the file, its row, its
 * body and its attachments, so a write that changes nothing keeps it.
 */
function draftVersion(account: string, d: DraftEntry): string {
  const key = `${account}/${d.id}`;
  const body = mock.draftExtra[key]?.body ?? fixtures.draftBodies[d.id] ?? "";
  const text = JSON.stringify([d, body, mock.draftAttachments[key] ?? []]);
  let hash = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) hash = Math.imul(hash ^ text.charCodeAt(i), 0x01000193);
  return (hash >>> 0).toString(16).padStart(8, "0");
}

/** Write a new draft at the top of the listing, as a rescan orders it (newest first). */
function writeDraft(
  account: string,
  fields: { id?: string; name?: string; to: string | null; cc: string | null; bcc?: string; subject: string; body?: string; signature?: string },
  source: DraftCreated["source"],
): DraftCreated {
  const id = fields.id ?? `fixture-draft-${mock.nextDraft++}`;
  const path = `/fixture/${account}/drafts/${fields.name ?? id}.md`;
  const entry: DraftEntry = {
    id,
    selector: draftSelector(account, id),
    path,
    status: "draft",
    to: fields.to || null,
    cc: fields.cc || null,
    bcc: fields.bcc || null,
    subject: fields.subject,
    date: "2026-09-30T12:00:00",
    valid: true,
    ready: Boolean(fields.to) && fields.subject !== "",
  };
  draftsOf(account).drafts.unshift(entry);
  mock.draftExtra[`${account}/${id}`] = { body: fields.body ?? "", ...(fields.signature ? { signature: fields.signature } : {}) };
  draftChanged(account, entry);
  return { account, id, selector: entry.selector, path, source, subject: fields.subject };
}

function findDraft(method: string, account: string, id: string): DraftEntry {
  const d = draftsOf(account).drafts.find((x) => x.id === id);
  if (!d) throw refusedRow(method, `no draft matches ${draftSelector(account, id)}`);
  return d;
}

function replySubject(subject: string): string {
  return /^re:/i.test(subject) ? subject : `Re: ${subject}`;
}

function fwdSubject(subject: string): string {
  return /^\s*(fw|fwd|wg):/i.test(subject) ? subject : `FW: ${subject}`;
}

function draftFromRow(cmd: string, account: string, args: Record<string, unknown>): DraftCreated {
  knownAccount(cmd, account);
  const method = cmd === "draft_reply" ? "draft.reply" : "draft.forward";
  const source = args.source as Source | undefined;
  if (source?.kind === "hit") {
    // The daemon builds the forward from the server's copy (PERSO-155).
    partsOfSource(method, account, source);
    const headers = args.headers as { to: string; cc: string; bcc: string; subject: string } | null | undefined;
    const f = headers ?? { to: "", cc: "", bcc: "", subject: "FW: Server-only match" };
    return writeDraft(account, { ...f, body: "> A message only the server holds." }, null);
  }
  const rowId = source?.kind === "row" ? source.row_id : Number(args.row_id);
  const hit = findRow(account, rowId);
  if (!hit) throw refusedRow(method, `${account} holds no message with row id ${String(rowId)}`);
  const row = hit[1];
  const headers = args.headers as { to: string; cc: string; bcc: string; subject: string } | null | undefined;
  const reply = cmd === "draft_reply";
  const derived = reply
    ? { to: row.from ?? "", cc: args.all ? (row.to ?? "") : "", bcc: "", subject: replySubject(row.subject ?? "") }
    : { to: "", cc: "", bcc: "", subject: fwdSubject(row.subject ?? "") };
  const f = headers ?? derived;
  return writeDraft(account, { ...f, body: `> ${row.body ?? ""}` }, { id: row.message_id, selector: row.selector });
}

function draftPreview(account: string, id: string): DraftPreview {
  const invalid = invalidDraft(account, id);
  if (invalid) throw draftInvalidError("draft.preview", invalid);
  const d = findDraft("draft.preview", account, id);
  const extra = mock.draftExtra[`${account}/${id}`];
  const body = extra?.body ?? fixtures.draftBodies[id] ?? "";
  const warnings = d.subject ? [] : ["the subject is empty"];
  return {
    account,
    id,
    selector: d.selector,
    path: d.path,
    from: "Me <me@example.com>",
    to: d.to,
    cc: d.cc,
    bcc: d.bcc,
    subject: d.subject ?? "",
    body,
    body_truncated: false,
    status: d.status,
    valid: d.valid,
    error: d.to ? null : "no recipient: to, cc and bcc are all empty",
    warnings,
    font_family: "Aptos",
    font_size: "11pt",
    signature: null,
  };
}

/** `draft_approve` or `draft_demote` over `ids`, in order, each failing alone. */
function setDraftStatus(cmd: string, account: string, ids: string[]): unknown {
  knownAccount(cmd, account);
  const method = cmd === "draft_approve" ? "draft.approve" : "draft.demote";
  const status = cmd === "draft_approve" ? "approved" : "draft";
  const out: { done: unknown[]; failed: unknown[] } = { done: [], failed: [] };
  for (const id of ids) {
    const invalid = invalidDraft(account, id);
    if (invalid) {
      out.failed.push({ id, error: draftInvalidError(method, invalid), invalid });
      continue;
    }
    const d = draftsOf(account).drafts.find((x) => x.id === id);
    if (!d) {
      out.failed.push({ id, error: refusedRow(method, `no draft matches ${draftSelector(account, id)}`) });
      continue;
    }
    d.status = status;
    draftChanged(account, d);
    out.done.push({ account, id, status, path: d.path });
  }
  return out;
}

async function answer(cmd: string, args: Record<string, unknown> = {}): Promise<unknown> {
  const account = String(args.account ?? "");
  const note = noteAnswer(cmd, args);
  if (note !== undefined) return note;
  switch (cmd) {
    case "subscribe_events": {
      mock.channel = args.on_event as Channel<GuiEvent>;
      const status = mock.connection;
      // As session.rs: the status at once, then the bootstrap once the daemon answered it.
      const delay = mock.daemonDelayMs;
      const bootstrapped = () => emit({ type: "rebootstrapped", cause: "subscribed", bootstrap: clone(mock.bootstrap) });
      queueMicrotask(() => {
        emit({ type: "connection", status });
        if (status.state !== "connected") return;
        if (delay > 0) setTimeout(bootstrapped, delay);
        else bootstrapped();
      });
      return undefined;
    }
    case "connection_status":
      return mock.connection;
    case "retry_connect":
    case "restart_daemon":
      return undefined;
    case "bootstrap":
      return clone(mock.bootstrap);
    case "version_info":
      return {
        app_version: "0.1.0",
        protocol_min: 1,
        protocol_max: 1,
        fixture: true,
        daemon: mock.connection.state === "connected" ? { daemon_version: "0.0.0-fixture", protocol: 1, instance_id: "fixture-instance-1" } : null,
        profile: mock.profile,
      } satisfies VersionInfo;
    case "list_accounts":
      return mock.accounts.map((a): AccountInfo => {
        const snap = mock.bootstrap.snapshot.accounts.find((x) => x.name === a.name);
        return {
          name: a.name,
          default: a.default,
          backend: a.backend,
          store_state: a.state,
          calendar_only: a.calendar_only,
          runtime_state: snap?.state ?? "opening",
          sync_health: snap?.sync_health.state ?? "unknown",
          outbox: mock.bootstrap.snapshot.outbox[a.name] ?? { queued: 0, failed: 0 },
        };
      });
    case "list_mailboxes":
      return mailboxListing(account);
    case "list_messages": {
      const mailbox = String(args.mailbox);
      if (mailbox === "drafts") {
        const listing = clone(mock.drafts[account]);
        if (listing) {
          listing.drafts = listing.drafts.map((d) => {
            const { note: _old, ...rest } = d;
            const note = mock.notes.stateOf(account, null, d.id);
            return note ? { ...rest, note } : rest;
          });
        }
        return { kind: "drafts", account, listing } satisfies MessageList;
      }
      if (args.conversations === true) return conversationListing(account, mailbox) satisfies MessageList;
      const rows = (mock.rows[account]?.[mailbox] ?? []).map(strip).map((r) => noted(account, { ...r, id: r.id + mock.rowShift }));
      return { kind: "messages", account, mailbox, total: rows.length, rows } satisfies MessageList;
    }
    case "message_thread": {
      const thread = threadListing(account, Number(args.row_id), String(args.mailbox));
      if (!thread) throw { kind: "not_found", message: `no message has row_id ${String(args.row_id)}`, code: -32602 };
      return thread;
    }
    case "message_text": {
      const rowId = Number(args.row_id);
      const hit = findRow(account, rowId);
      if (!hit) throw { kind: "not_found", message: `no message has row_id ${rowId}`, code: -32602 };
      // A row a test marked `pending` answers as the daemon does while it
      // fetches an evicted body from the server (PERSO-205).
      const pending = (hit[1] as { pending?: string | null }).pending;
      if (pending) return { account, row_id: rowId, body: `(${pending})`, transient: true, truncated: false } satisfies MessageText;
      // `body_limit` cuts the body as the daemon does, `truncated` saying so (D4).
      const body = hit[1].body ?? null;
      const limit = typeof args.body_limit === "number" ? args.body_limit : null;
      const cut = body !== null && limit !== null && body.length > limit;
      return { account, row_id: rowId, body: cut ? body.slice(0, limit) : body, transient: false, truncated: cut } satisfies MessageText;
    }
    case "message_html_meta": {
      const rowId = Number(args.row_id);
      const hit = findRow(account, rowId);
      if (!hit) throw { kind: "not_found", message: `no message has row_id ${rowId}`, code: -32602 };
      const [mailbox, r] = hit;
      const present = (v: string | null) => (v ? v : null);
      return {
        row_id: rowId,
        html_url: `mpmsg://localhost/${account}/${rowId}`,
        selector: r.selector,
        account,
        mailbox,
        message_id: r.message_id,
        from: present(r.from),
        to: present(r.to),
        cc: present(r.cc),
        subject: present(r.subject),
        date: present(r.date_display),
        flags: [r.flags.seen ? "read" : null, r.flags.answered ? "answered" : null, r.flags.flagged ? "flagged" : null].filter(
          (f): f is string => f !== null,
        ),
        invite: r.is_invite,
        attachments: (r.attachments ?? []).map((a) => ({ ...a, inline: a.inline ?? false })),
      } satisfies MessageMeta;
    }
    case "intercepted_urls": {
      const drained = mock.interceptLog;
      mock.interceptLog = [];
      return drained;
    }
    case "open_external":
      return undefined;
    // updates.rs: the check never rejects, the install and the restart reject with a string.
    case "update_check":
      return clone(mock.updateCheck);
    case "update_status":
      return clone(mock.updateStatus);
    case "update_skip":
      return null;
    case "update_install": {
      const channel = args.on_progress as Channel<UpdateProgress>;
      return new Promise<null>((resolve, reject) => {
        mock.updateInstalls.push({ channel, resolve: () => resolve(null), reject });
      });
    }
    case "update_restart":
      if (mock.updateRestartFailure !== null) throw mock.updateRestartFailure;
      return null;
    case "search_local": {
      // fixture.rs's `matches`: subject, sender or body, case-insensitive.
      const params = args.params as { account: string; query: string; mailbox?: string; order?: SearchOrder };
      const q = params.query.trim().toLowerCase();
      // The daemon's refusal of a query that does not parse.
      const unparsed = parseRefusal(params.query.trim());
      if (unparsed !== null) throw { kind: "protocol", message: unparsed, code: -32602 } satisfies GuiError;
      // The daemon's refusal of a term its index has no column for.
      if (/(?:^|[\s(])(to|cc):/.test(q)) {
        throw { kind: "protocol", message: LOCAL_REFUSAL, code: -32602 } satisfies GuiError;
      }
      const hits: LocalSearchHit[] = [];
      for (const [mailbox, rows] of Object.entries(mock.rows[params.account] ?? {})) {
        // A slug or, as the form sends it, the sidebar label.
        if (params.mailbox && params.mailbox.toLowerCase() !== mailbox.toLowerCase()) continue;
        for (const r of rows) {
          const text = `${r.subject ?? ""}\n${r.from ?? ""}\n${r.body ?? ""}`.toLowerCase();
          if (text.includes(q)) hits.push({ ...strip(r), id: r.id + mock.rowShift, mailbox });
        }
      }
      // The daemon's order (PERSO-273), newest first when none is asked; the
      // fixture has no rank, so relevance keeps its own order. A test sets
      // `searchEcho` to answer as a daemon that echoes another, or none.
      const order = params.order ?? "newest";
      if (order !== "relevance") {
        const sign = order === "oldest" ? 1 : -1;
        hits.sort((a, b) => sign * (a.date_sort < b.date_sort ? -1 : a.date_sort > b.date_sort ? 1 : 0));
      }
      const echoed: SearchOrder = mock.searchEcho === undefined ? order : (mock.searchEcho ?? "relevance");
      return { hits, order: echoed };
    }
    case "search_query":
      return searchPlan(args.form as SearchForm);
    case "search_server_start":
      return { operation_id: `op-${mock.nextOp++}` };
    case "search_server_cancel":
      return mock.cancelOutcome;
    case "message_archive":
    case "message_delete":
    case "message_move":
    case "message_set_flag":
    case "message_set_read":
      return mutate(cmd, account, args);
    case "draft_discard": {
      knownAccount(cmd, account);
      const out: { done: { account: string; id: string; selector: string; status: string }[]; failed: { id: string; error: unknown }[] } = { done: [], failed: [] };
      for (const id of args.ids as string[]) {
        const drafts = mock.drafts[account]?.drafts ?? [];
        const at = drafts.findIndex((d) => d.id === id);
        const selector = `mp://${account}/drafts/${id}`;
        // An id no draft that parses has may be the stem of a skipped file,
        // which the daemon retires with no status to guard.
        const skipped = mock.drafts[account]?.skipped ?? [];
        const skip = at < 0 ? skipped.findIndex((k) => stemOf(k.path) === id) : -1;
        if (skip >= 0) {
          skipped.splice(skip, 1);
          emitEnvelope("state.remove", { resource: `draft:${account}/${id}` });
          out.done.push({ account, id, selector, status: "invalid" });
          continue;
        }
        if (at < 0 || drafts[at].status === "approved") {
          const why = at < 0 ? `no draft matches ${selector}` : `${selector} is approved, a queued send`;
          out.failed.push({ id, error: refusedRow("draft.discard", why) });
          continue;
        }
        const [gone] = drafts.splice(at, 1);
        emitEnvelope("state.remove", { resource: `draft:${account}/${id}` });
        out.done.push({ account, id, selector, status: gone.status });
      }
      return out;
    }
    case "draft_create": {
      knownAccount(cmd, account);
      const name = String(args.name).replace(/\.md$/, "");
      if (draftsOf(account).drafts.some((d) => stemOf(d.path) === name)) {
        throw refusedRow("draft.create", `A draft already exists at /fixture/${account}/drafts/${name}.md`);
      }
      const headers = (args.headers as { to: string; cc: string; bcc: string; subject: string } | null) ?? null;
      // The daemon records a signature the caller named, never the account default, in `signature:`.
      const named = args.no_signature ? null : ((args.signature as string | null)?.trim() ? (args.signature as string) : null);
      const sig = args.no_signature ? null : ((args.signature as string | null) ?? mock.signatures.defaults[account] ?? null);
      const typed = typeof args.body === "string" ? args.body.trim() : "";
      const block = sig ? `${mock.signatures.signatures[sig] ?? ""}\n` : "";
      const body = typed ? `${typed}\n${block ? `\n${block}` : ""}` : block ? `\n\n${block}` : "";
      return writeDraft(
        account,
        {
          name,
          to: headers?.to ?? null,
          cc: headers?.cc ?? null,
          bcc: headers?.bcc ?? "",
          subject: headers?.subject ?? "",
          body,
          ...(named ? { signature: named } : {}),
        },
        null,
      );
    }
    case "draft_reply":
    case "draft_forward":
      return draftFromRow(cmd, account, args);
    case "draft_from_message": {
      knownAccount(cmd, account);
      const m = args.message as DraftMessage;
      const kind = String(args.kind);
      const fields =
        kind === "forward"
          ? { to: "", cc: "", subject: fwdSubject(m.subject) }
          : { to: m.reply_to ?? m.from, cc: kind === "reply_all" ? m.to : "", subject: replySubject(m.subject) };
      return writeDraft(account, { ...fields, body: `> ${m.body_text}` }, null);
    }
    case "draft_path": {
      knownAccount(cmd, account);
      const id = String(args.id);
      const invalid = invalidDraft(account, id);
      if (invalid) return { account, id, selector: draftSelector(account, id), path: invalid.path, status: "invalid" };
      const d = findDraft("draft.path", account, id);
      return { account, id, selector: d.selector, path: d.path, status: d.status };
    }
    case "draft_approve":
    case "draft_demote":
      return setDraftStatus(cmd, account, args.ids as string[]);
    case "draft_validate": {
      knownAccount(cmd, account);
      const id = String(args.id);
      const invalid = invalidDraft(account, id);
      if (invalid) {
        const error = invalid.diagnostics[0].message;
        return { account, reports: [{ id, selector: draftSelector(account, id), valid: false, error, warnings: [] }] };
      }
      const p = draftPreview(account, id);
      return { account, reports: [{ id, selector: p.selector, valid: p.error === null, error: p.error, warnings: p.warnings }] };
    }
    case "draft_preview":
      knownAccount(cmd, account);
      return draftPreview(account, String(args.id));
    case "draft_set_recipients": {
      knownAccount(cmd, account);
      const d = findDraft("draft.path", account, String(args.id));
      d.to = String(args.to) || null;
      d.cc = String(args.cc) || null;
      d.bcc = String(args.bcc) || null;
      if (typeof args.subject === "string") d.subject = args.subject;
      d.ready = Boolean(d.to) && Boolean(d.subject);
      const key = `${account}/${d.id}`;
      mock.draftExtra[key] = { body: mock.draftExtra[key]?.body ?? fixtures.draftBodies[d.id] ?? "" };
      draftChanged(account, d);
      return { account, id: d.id, selector: d.selector, path: d.path, status: d.status };
    }
    case "draft_resolve": {
      // `draft.resolve` (PERSO-395), as `draft_mirror::resolve` settles it: a
      // conflict copy `<name>.conflict.md` or `<name>.conflict-<n>.md`, or the
      // draft `<name>.md` of exactly one; the side not kept leaves the listing.
      // The fixture has no frontmatter, so the file names pair them, and the
      // draft's id is its file's stem. A send holding either draft is not
      // refused: the fixture's outbox rows name no draft.
      knownAccount(cmd, account);
      const drafts = draftsOf(account).drafts;
      const named = findDraft("draft.resolve", account, String(args.id));
      const sel = (id: string) => draftSelector(account, id);
      const originalPath = (d: DraftEntry) => d.path.match(/^(.*)\.conflict(-\d+)?\.md$/)?.[1];
      let copy = named;
      if (originalPath(named) === undefined) {
        const copies = drafts.filter((d) => originalPath(d) === named.path.replace(/\.md$/, ""));
        if (copies.length === 0) throw refusedRow("draft.resolve", `${sel(named.id)} is not in conflict`);
        if (copies.length > 1) {
          const names = copies.map((d) => sel(d.id)).join(", ");
          throw refusedRow("draft.resolve", `${sel(named.id)} has ${copies.length} conflict copies (${names}); resolve each of them on its own`);
        }
        copy = copies[0];
      }
      const draftPath = `${originalPath(copy)}.md`;
      const originalId = stemOf(draftPath);
      const original = drafts.find((d) => d.path === draftPath);
      if (!original && draftsOf(account).skipped.some((k) => k.path === draftPath)) {
        throw refusedRow(
          "draft.resolve",
          `${sel(copy.id)} is the conflict copy of ${sel(originalId)}, whose file ${draftPath} does not parse: fix or close it first`,
        );
      }
      const keep = String(args.keep);
      if (keep === "server" && !original) {
        throw refusedRow(
          "draft.resolve",
          `${sel(copy.id)} is the conflict copy of ${sel(originalId)}, which is no longer in the drafts directory: there is no server text to keep, only --keep local`,
        );
      }
      const [kept, gone] = keep === "local" ? [copy, original] : [original!, copy];
      if (keep === "local") kept.path = draftPath;
      // The local text is owed to the server; the server's text is what it holds.
      kept.server = { state: keep === "local" ? "pending" : "synced", synced_at: kept.server?.synced_at ?? null };
      if (gone) {
        drafts.splice(drafts.indexOf(gone), 1);
        emitEnvelope("state.remove", { resource: `draft:${account}/${gone.id}` });
      }
      draftChanged(account, kept);
      return { account, id: kept.id, selector: sel(kept.id), path: kept.path, kept: keep, dropped: gone?.id ?? null };
    }
    case "message_attachments": {
      // `message.attachments`: reading order, each part keeping its stored index.
      const listed = partsOfSource("message.attachments", account, args.source as Source).map((p, part) => ({ part, ...p }));
      return [...listed.filter((p) => !p.inline), ...listed.filter((p) => p.inline)];
    }
    case "attachment_open": {
      const name = partOfSource("message.materialise_attachment", account, args.source as Source, Number(args.part));
      const path = `/fixture/runtime/handles/h-${mock.nextHandle++}/${name}`;
      mock.opened.push(path);
      return { name, path };
    }
    case "attachment_save": {
      const typed = String(args.dest_dir).trim();
      const dir = expandHome(typed);
      if (!dir.startsWith("/")) throw { kind: "protocol", message: `\`${typed}\` is not an absolute path; start it with / or ~`, code: null };
      const out: { dir: string; saved: unknown[]; failed: unknown[] } = { dir, saved: [], failed: [] };
      for (const part of args.parts as number[]) {
        try {
          const name = partOfSource("message.materialise_attachment", account, args.source as Source, part);
          out.saved.push({ part, name, path: saveName(dir, name) });
        } catch (error) {
          out.failed.push({ part, error });
        }
      }
      return out;
    }
    case "message_export": {
      const typed = String(args.dest_dir).trim();
      const dir = expandHome(typed);
      if (!dir.startsWith("/")) throw { kind: "protocol", message: `\`${typed}\` is not an absolute path; start it with / or ~`, code: null };
      const source = args.source as Source;
      if (source.kind === "hit") {
        // The daemon's copy of the server's raw message, named off its own headers.
        partsOfSource("message.materialise_eml", account, source);
        const name = emlName("Server-only match", "Mon, 3 Mar 2025 09:00:00 +0100");
        return { name, path: saveName(dir, name) };
      }
      const hit = findRow(account, source.row_id);
      if (!hit) throw refusedRow("message.materialise_eml", `no message has row_id ${source.row_id}`);
      const name = emlName(hit[1].subject ?? "", hit[1].date_display ?? null);
      return { name, path: saveName(dir, name) };
    }
    case "html_open": {
      const rowId = Number(args.row_id);
      if (!findRow(account, rowId)) throw refusedRow("message.materialise_html", `no message has row_id ${rowId}`);
      if (!(String(rowId - mock.rowShift) in fixtures.html)) return null;
      const path = `/fixture/runtime/handles/h-${mock.nextHandle++}/message.html`;
      mock.opened.push(path);
      return { name: "message.html", path };
    }
    case "hit_html_open": {
      const path = `/fixture/cache/renditions/hit-${mock.nextHandle++}/message.html`;
      mock.opened.push(path);
      return { name: "message.html", path };
    }
    case "draft_html_open": {
      knownAccount(cmd, account);
      const id = String(args.id);
      const invalid = invalidDraft(account, id);
      if (invalid) throw draftInvalidError("draft.html", invalid);
      findDraft("draft.html", account, id);
      const path = `/fixture/cache/renditions/draft-${id.replace(/[^A-Za-z0-9_-]/g, "_")}/message.html`;
      mock.opened.push(path);
      return { name: "message.html", path };
    }
    case "draft_attachments":
      knownAccount(cmd, account);
      return draftAttachmentsOf(account, String(args.id));
    case "draft_attach": {
      knownAccount(cmd, account);
      const id = String(args.id);
      const typed = String(args.path).trim();
      const file = expandHome(typed);
      if (!file.startsWith("/")) throw { kind: "protocol", message: `\`${typed}\` is not an absolute path; start it with / or ~`, code: null };
      if (!mock.files.has(file)) throw { kind: "not_found", message: `No such file: ${typed}`, code: null };
      const entries = (mock.draftAttachments[`${account}/${id}`] ??= []);
      const draftPath = findDraft("draft.path", account, id).path;
      const dup = entries.find((e) => resolveEntry(e, draftPath) === file);
      if (dup) throw { kind: "protocol", message: `${dup} is already attached`, code: null };
      entries.push(typed);
      draftChanged(account, findDraft("draft.path", account, id));
      return draftAttachmentsOf(account, id);
    }
    case "draft_attachment_remove": {
      knownAccount(cmd, account);
      const id = String(args.id);
      const entries = mock.draftAttachments[`${account}/${id}`] ?? [];
      const index = Number(args.index);
      if (index >= entries.length) throw { kind: "not_found", message: `the draft lists ${entries.length} attachments, no number ${index + 1}`, code: null };
      entries.splice(index, 1);
      draftChanged(account, findDraft("draft.path", account, id));
      return draftAttachmentsOf(account, id);
    }
    case "draft_attachment_open": {
      knownAccount(cmd, account);
      const listed = draftAttachmentsOf(account, String(args.id)).attachments[Number(args.index)];
      if (listed === undefined) throw { kind: "not_found", message: `no attachment ${Number(args.index) + 1}`, code: null };
      const { entry } = listed;
      let path = listed.path;
      if (listed.folder) {
        if (args.file === undefined || args.file === null) throw { kind: "protocol", message: `${entry} is a folder; open one of its files`, code: null };
        const n = Number(args.file);
        if (n >= listed.files.length) throw { kind: "not_found", message: `${entry} holds ${listed.files.length} files to send, no number ${n + 1}`, code: null };
        path = listed.files[n];
      }
      if (!mock.files.has(path)) throw { kind: "not_found", message: `${entry} is missing: no file at ${path}`, code: null };
      mock.opened.push(path);
      return { name: path.slice(path.lastIndexOf("/") + 1), path };
    }
    case "message_fetch": {
      knownAccount(cmd, account);
      const messageId = String(args.message_id);
      const label = String(args.mailbox);
      const box = fixtures.bootstrap.snapshot.mailboxes[account]?.find(
        (m) => m.label.toLowerCase() === label.toLowerCase() || m.slug === label.toLowerCase(),
      );
      if (!box) throw { kind: "protocol", message: `message.fetch: the daemon refused the call: no mailbox \`${label}\` (-32602)`, code: -32602 };
      for (const [mailbox, rows] of Object.entries(mock.rows[account] ?? {})) {
        const r = rows.find((x) => x.message_id === messageId);
        if (r) return { account, mailbox, uid: r.uid, row_id: r.id + mock.rowShift, selector: r.selector, already_present: true };
      }
      if (messageId !== "<server-only@fixture.example>") {
        throw { kind: "protocol", message: `The fetch failed: no message ${messageId} in ${label} on the server`, code: null };
      }
      const id = Math.max(...Object.values(mock.rows).flatMap((b) => Object.values(b).flatMap((rs) => rs.map((r) => r.id)))) + 1;
      const selector = `mp://${account}/${box.slug}/server-only@fixture.example`;
      const row = {
        id,
        uid: id,
        message_id: messageId,
        from: "Old Friend <old@example.com>",
        to: "me@example.com",
        cc: null,
        reply_to: null,
        bcc: null,
        subject: "The old thread",
        date_sort: "2025-03-03T08:00:00",
        date_display: "Mon, 3 Mar 2025 09:00:00 +0100",
        flags: { seen: true, answered: false, forwarded: false, flagged: false },
        has_attachments: false,
        is_invite: false,
        selector,
        body: "The old thread.",
        attachments: [],
      } as unknown as FixtureRow;
      ((mock.rows[account] ??= {})[box.slug] ??= []).unshift(row);
      emitEnvelope("state.invalidate", { resource: `mailbox:${account}/${box.slug}`, scope: { query: "counts" } });
      return { account, mailbox: box.slug, uid: id, row_id: id + mock.rowShift, selector, already_present: false };
    }
    case "signature_list": {
      knownAccount(cmd, account);
      return signatureListing(account);
    }
    case "signature_read": {
      const name = signatureName(String(args.name));
      signatureKnown(name);
      return { name, path: signaturePath(name), content: mock.signatures.signatures[name] };
    }
    case "signature_create": {
      const name = signatureName(String(args.name));
      if (name in mock.signatures.signatures) throw signatureRefusal(`a signature named '${name}' already exists`);
      mock.signatures.signatures[name] = "";
      emitEnvelope("signature.changed", { name, path: signaturePath(name) });
      return { name, path: signaturePath(name), content: "" };
    }
    case "signature_rename": {
      knownAccount(cmd, account);
      const old = signatureName(String(args.old));
      const name = signatureName(String(args.new));
      if (old === name) return signatureListing(account);
      signatureKnown(old);
      if (name in mock.signatures.signatures) throw signatureRefusal(`a signature named '${name}' already exists`);
      mock.signatures.signatures[name] = mock.signatures.signatures[old];
      delete mock.signatures.signatures[old];
      retargetDefaults(old, name);
      emitEnvelope("signature.removed", { name: old });
      emitEnvelope("signature.changed", { name, path: signaturePath(name) });
      return signatureListing(account);
    }
    case "signature_delete": {
      knownAccount(cmd, account);
      const name = signatureName(String(args.name));
      signatureKnown(name);
      delete mock.signatures.signatures[name];
      retargetDefaults(name, null);
      emitEnvelope("signature.removed", { name });
      return signatureListing(account);
    }
    case "signature_set_default": {
      knownAccount(cmd, account);
      const raw = args.name as string | null | undefined;
      if (raw == null) {
        delete mock.signatures.defaults[account];
      } else {
        const name = signatureName(raw);
        signatureKnown(name);
        mock.signatures.defaults[account] = name;
      }
      return signatureListing(account);
    }
    case "sender_block":
      return blockSender(String(args.address ?? ""));
    case "sender_unblock":
      return unblockSender(String(args.address ?? ""));
    case "sender_list":
      return { entries: [...mock.blocked] } satisfies BlockedSenders;
    case "editor_open": {
      const path = String(args.path);
      mock.editorOpens.push(path);
      const failure = mock.editorFailure;
      mock.editorFailure = null;
      if (failure) throw failure;
      return { editor: `code --wait '${path}'`, source: "probe", fixture: mock.editorFixture };
    }
    case "message_markdown_path": {
      const name = markdownName(account, args.source as Source);
      return { name, path: `/fixture/runtime/handles/h-${mock.nextHandle++}/${name}` };
    }
    case "message_markdown_open": {
      const path = `/fixture/runtime/handles/h-${mock.nextHandle++}/${markdownName(account, args.source as Source)}`;
      mock.editorOpens.push(path);
      const failure = mock.editorFailure;
      mock.editorFailure = null;
      if (failure) throw failure;
      return { editor: `code --wait '${path}'`, source: "probe", fixture: mock.editorFixture };
    }
    case "config_open":
    case "log_open": {
      if (cmd === "config_open" && mock.configState === "absent") throw { kind: "not_found", message: NO_CONFIG, code: null };
      if (cmd === "log_open" && !mock.logExists) throw { kind: "not_found", message: `No log file found at ${MOCK_LOG_PATH}`, code: null };
      const path = cmd === "config_open" ? MOCK_CONFIG_PATH : MOCK_LOG_PATH;
      if (cmd === "config_open") {
        mock.configOpened = true;
        mock.configSaved = false;
      }
      mock.editorOpens.push(path);
      const failure = mock.editorFailure;
      mock.editorFailure = null;
      if (failure) throw failure;
      return { editor: `code --wait '${path}'`, source: "probe", fixture: mock.editorFixture };
    }
    case "config_get":
      return {
        revision: mock.configRevision,
        path: MOCK_CONFIG_PATH,
        state: mock.configState,
        config: clone(mock.config),
      } satisfies ConfigSnapshot;
    // fixture.rs's `account.credentials`: a password is there once stored here, a Graph token always valid,
    // and an account naming the retired `oauth2` mode reports nothing.
    case "account_credentials":
      return {
        accounts: mock.config.accounts.map((a) => {
          const auth = a.auth_method || "password";
          const password = auth === "password";
          const stored = (kind: string) => mock.passwords.some((p) => p.account === a.name && (p.kind === kind || p.kind === null));
          // fixture.rs's `shared_password`: one is missing, or the last write was of both.
          const writes = mock.passwords.filter((p) => p.account === a.name);
          const last = writes[writes.length - 1];
          const shared = !(stored("imap") && stored("smtp")) || last?.kind === null;
          return {
            account: a.name,
            auth_method: auth,
            smtp_password: password ? stored("smtp") : null,
            imap_password: password ? stored("imap") : null,
            shared_password: password ? shared : null,
            token: auth === "graph" ? ("valid" as const) : null,
            missing_scopes: [],
            rejected_logins: mock.loginRejected.filter((r) => r.account === a.name).map((r) => r.login),
          };
        }),
      } satisfies AccountCredentials;
    // fixture.rs's `config.add_account` and `config.init`, their refusals in the daemon's words.
    case "config_add_account": {
      const draft = args.account as AccountDraft;
      if (mock.configState === "absent") {
        throw { kind: "protocol", code: -32602, message: `there is no configuration at ${MOCK_CONFIG_PATH}; write one with config.init first` };
      }
      if (mock.config.accounts.some((a) => a.name === draft.name)) {
        throw { kind: "protocol", code: -32602, message: `an account named ${draft.name} is already configured` };
      }
      return { added: [configureAccount(draft)], updated: [], removed: [] };
    }
    case "config_init": {
      const draft = args.account as AccountDraft;
      if (mock.configState !== "absent") {
        throw { kind: "protocol", code: -32602, message: `a configuration already exists at ${MOCK_CONFIG_PATH}; edit it and call config.reload` };
      }
      return { path: MOCK_CONFIG_PATH, added: [configureAccount(draft)], updated: [], removed: [] };
    }
    // fixture.rs's `config.oauth2_login`: its refusals, then a sign-in a test reports and settles.
    case "config_oauth2_login": {
      const candidate = args.candidate as AccountDraft | undefined;
      if (candidate && candidate.name !== account) {
        throw { kind: "protocol", code: -32602, message: `the candidate is named ${candidate.name}, not ${account}` };
      }
      const a = candidate ?? mock.config.accounts.find((x) => x.name === account);
      if (!a) throw { kind: "not_found", code: -32005, message: `Account '${account}' not found in config` };
      if (a.auth_method === "oauth2") throw { kind: "protocol", code: -32602, message: retiredOauth2Message(account) };
      if (a.auth_method !== "graph") {
        throw {
          kind: "protocol",
          code: -32602,
          message: `Account '${account}' uses auth_method = "password", not "graph". Set auth_method = "graph" in config.toml to sign in to Microsoft 365.`,
        };
      }
      const operation_id = `fixture-oauth-${mock.nextSignIn++}`;
      mock.signIns.push({ operation_id, account, staged: candidate !== undefined });
      return { operation_id };
    }
    // fixture.rs's `config.probe`: the daemon's refusals, then a verdict.
    case "config_probe": {
      const draft = args.account as AccountDraft;
      const check = String(args.check);
      const password = args.password as string | undefined;
      const auth = draft.auth_method ?? "password";
      const name = draft.name;
      if (auth === "graph" && (check === "smtp" || check === "imap")) {
        throw { kind: "protocol", code: -32602, message: `${name} has auth_method = "graph" and no SMTP or IMAP server to test` };
      }
      if (auth !== "graph" && check === "graph") {
        throw { kind: "protocol", code: -32602, message: `${name} does not use auth_method = "graph"` };
      }
      if (auth === "password" && password === undefined) {
        throw { kind: "protocol", code: -32602, message: "a password account is probed with its password" };
      }
      const staged = mock.stagedSignIns.has(name);
      if (auth === "graph" && !staged && mock.config.accounts.some((a) => a.name === name)) {
        throw { kind: "protocol", code: -32602, message: probeConfiguredRefusal(name) };
      }
      if (auth === "graph" && !staged) {
        return { ok: false, error: `no OAuth2 sign-in is staged for the candidate ${name}; sign in first`, mailboxes: [] };
      }
      if (password === PROBE_WRONG_PASSWORD) return { ok: false, error: probeRefused(check), mailboxes: [] };
      if (check === "mailboxes") {
        return { ok: true, error: null, mailboxes: auth === "graph" ? [...PROBE_GRAPH_FOLDERS] : [...(mock.probeListing ?? PROBE_IMAP_MAILBOXES)] };
      }
      return { ok: true, error: null, mailboxes: [] };
    }
    case "operation_cancel": {
      // Every operation the mock keeps running until a test settles it.
      const id = String(args.operation_id);
      const runs: { operation_id: string }[][] = [mock.signIns, mock.rebuilds, mock.rsvps, mock.invitesSent, mock.eventCreates, mock.eventChanges, mock.syncs];
      const list = runs.find((l) => l.some((r) => r.operation_id === id));
      if (!list) return "already_settled";
      list.splice(
        list.findIndex((r) => r.operation_id === id),
        1,
      );
      emitEnvelope("operation.finished", {
        operation_id: id,
        state: "cancelled",
        error: { code: -32008, message: "operation_cancelled", data: { operation_id: id } },
      });
      return "cancelled";
    }
    case "config_reload":
      return reloadMockConfig();
    case "config_reload_if_changed":
      if (!mock.configOpened || !mock.configSaved) return null;
      mock.configSaved = false;
      return reloadMockConfig();
    case "config_set_password": {
      // fixture.rs's: no kind is one password stored as both, the IMAP one first (PERSO-297).
      const kind = args.kind == null ? null : String(args.kind);
      const configured = mock.config.accounts.find((a) => a.name === account);
      if (!configured) {
        throw { kind: "not_found", message: `no account named ${account} is configured`, code: -32005 };
      }
      if (configured.auth_method === "graph") {
        throw {
          kind: "protocol",
          code: -32602,
          message: `account ${account} signs in with Microsoft (auth_method = "graph") and has no password; sign it in with mp config oauth2-login -A ${account}`,
        };
      }
      mock.passwords.push({ account, kind, value: REDACTED });
      mock.loginRejected = mock.loginRejected.filter((r) => r.account !== account);
      const kinds = kind === null ? ["imap", "smtp"] : [kind];
      const keys = kinds.map((k) => `${k}-password-${account}`);
      return { stored: true, account, kind: kind ?? "", key: kind === null ? "" : keys[0], kinds, keys } satisfies SecretStored;
    }
    case "editor_setting_get":
    case "editor_setting_set": {
      if (cmd === "editor_setting_set") storeSetting("editor", (args.editor as string | null) ?? null);
      const editor = mock.settings.get("editor") ?? null;
      return {
        editor,
        file: "/fixture/config/desktop.json",
        env_override: null,
        effective: editor ?? "code --wait {path}",
        effective_source: editor ? "setting" : "probe",
        // terminal.rs `route`: a terminal editor in the setting runs embedded; the probe found code.
        route: editor && isTerminalEditor(editor) ? "embedded" : "external",
      };
    }
    // settings.rs: the known keys only, `null` or a blank value removes one.
    case "setting_get":
      return mock.settings.get(settingKey(args.key)) ?? null;
    case "setting_set": {
      const key = settingKey(args.key);
      storeSetting(key, (args.value as string | null) ?? null);
      return mock.settings.get(key) ?? null;
    }
    case "send_hold_status": {
      const only = args.account as string | null;
      return { holds: mock.holds.filter((h) => only === null || only === undefined || h.account === only) };
    }
    case "send_cancel_hold": {
      const id = String(args.operation_id);
      const at = mock.holds.findIndex((h) => h.operation_id === id);
      if (at < 0) throw refusedRow("send.cancel_hold", `no hold is running for ${id}`);
      const [hold] = mock.holds.splice(at, 1);
      emitEnvelope("send.hold_cancelled", { ...hold, remaining_secs: 0 });
      return { cancelled: true, operation_id: id, revision: mock.revision };
    }
    case "sync_trigger": {
      knownAccount(cmd, account);
      const operation_id = `fixture-op-${mock.nextSync++}`;
      mock.syncs.push({ operation_id, account });
      return { operation_id };
    }
    case "send_draft":
      return sendDraft(account, String(args.id));
    case "send_approved": {
      knownAccount(cmd, account);
      const operation_id = `fixture-send-${mock.nextSend++}`;
      const first = draftsOf(account).drafts.find((d) => d.status === "approved");
      const held = mock.sendHeld && first !== undefined;
      if (held) armSendHold(operation_id, account, first);
      return { operation_id, held, approved: false };
    }
    case "outbox_list":
      knownAccount(cmd, account);
      return outboxListing(account);
    case "calendar_list": {
      const only = args.account == null ? null : String(args.account);
      if (only !== null) knownAccount(cmd, only);
      return clone(mock.calendars.filter((c) => only === null || c.account === only));
    }
    case "calendar_freebusy":
      return freeBusyOf(cmd, args.params as CalendarFreeBusyParams);
    case "calendar_reminders":
      return clone(mock.reminders);
    case "reminder_dismiss":
    case "reminder_snooze": {
      knownAccount(cmd, account);
      const event = String(args.event);
      if (!mock.events.some((e) => e.account === account && e.id === event)) {
        throw { kind: "protocol", code: -32602, message: `${account} has no event ${event}` };
      }
      mock.reminders = mock.reminders.filter((r) => !(r.account === account && r.event === event));
      emitEnvelope("calendar.reminders_changed", { account });
      return null;
    }
    case "reminder_notify_test":
      mock.testNotifications += 1;
      return null;
    case "calendar_set_visibility": {
      knownAccount(cmd, account);
      const c = mock.calendars.find((x) => x.account === account && x.id === String(args.calendar));
      if (!c) {
        throw {
          kind: "not_found",
          code: -32602,
          message: `calendar.set_visibility: the daemon refused the call: ${account} has no calendar ${String(args.calendar)}; calendar.list names them (-32602)`,
        };
      }
      c.visible = Boolean(args.visible);
      emitEnvelope("calendar.changed", { account });
      return null;
    }
    case "calendar_view":
      return calendarViewOf(String(args.start), String(args.end), args.zone == null ? null : String(args.zone));
    case "event_respond": {
      knownAccount(cmd, account);
      const response = String(args.response);
      const event = String(args.event);
      const refuse = (message: string) => ({ kind: "protocol", code: -32602, message });
      if (!["accept", "tentative", "decline"].includes(response)) {
        throw { kind: "protocol", code: null, message: `An answer is accept, tentative or decline, not "${response}"` };
      }
      const proposed = (args.proposed_time ?? null) as EventProposedTime | null;
      if (proposed && response === "accept") throw refuse(PROPOSAL_WITH_ACCEPT_REFUSAL);
      const held = mock.events.find((x) => x.account === account && x.id === event);
      if (!held) throw refuse(`${account} has no event ${event}`);
      if (proposed && event.startsWith("imip:")) throw refuse(IMIP_PROPOSAL_REFUSAL);
      const sendResponse = args.send_response == null ? true : Boolean(args.send_response);
      if (!sendResponse && event.startsWith("imip:")) throw refuse(IMIP_SILENT_REFUSAL);
      const comment = typeof args.comment === "string" && args.comment.trim() ? args.comment.trim() : null;
      if (!sendResponse && proposed) throw refuse(SILENT_PROPOSAL_REFUSAL);
      if (!sendResponse && comment) throw refuse(SILENT_COMMENT_REFUSAL);
      if (proposed) {
        // The daemon's refusals of a proposal, word for word.
        const title = held.summary;
        if (held.cancelled) throw refuse(`${title} was cancelled by its organizer; there is no time to move`);
        if (held.is_organizer) throw refuse(`You organize ${title}; change its time with event.update instead of proposing one`);
        if (!held.allow_new_time_proposals) throw refuse(`The organizer of ${title} does not accept new time proposals`);
      }
      const operation_id = `fixture-respond-${mock.nextRsvp++}`;
      let proposedSlot: { start: string; end: string } | null = null;
      if (proposed) {
        const from = new Date(proposed.start);
        const length = held.time.kind === "timed" ? Date.parse(held.time.end) - Date.parse(held.time.start) : 86_400_000;
        const to = proposed.end ? new Date(proposed.end) : new Date(from.getTime() + length);
        proposedSlot = { start: from.toISOString().replace(".000Z", "Z"), end: to.toISOString().replace(".000Z", "Z") };
      }
      mock.rsvps.push({ operation_id, account, event, response, comment, send_response: sendResponse, proposed_time: proposed, proposed_slot: proposedSlot });
      return { operation_id };
    }
    case "event_create": {
      const params = args.params as EventCreateParams;
      const account = params.account;
      knownAccount(cmd, account);
      const refuse = (message: string) => ({ kind: "protocol", code: -32602, message });
      const e = params.event;
      if (!e.summary.trim()) throw refuse("An event needs a summary");
      const calendar = mock.calendars.find(
        (c) => c.account === account && c.features.includes("write") && (params.calendar ? c.id === params.calendar : c.is_default),
      );
      if (!calendar) throw refuse(`${account} has no calendar ${params.calendar ?? "by default"} that takes new events`);
      if (!calendar.can_edit) throw refuse(`The calendar ${calendar.name} of ${account} is read-only`);
      const n = mock.nextEventCreate++;
      const operation_id = `fixture-create-${n}`;
      const transaction_id = params.transaction_id ?? `mp-fixture-${n}`;
      const time: CalendarEvent["time"] = e.all_day
        ? { kind: "all-day", start: e.start, end: e.end ?? e.start }
        : { kind: "timed", start: new Date(e.start).toISOString(), end: new Date(e.end ?? e.start).toISOString(), zone: e.zone ?? "UTC" };
      const event: CalendarEvent = {
        account,
        calendar: calendar.id,
        id: `AAMk-created-${n}`,
        uid: `created-${n}@fixture.example.com`,
        kind: "single",
        summary: e.summary.trim(),
        time,
        location: e.location,
        body: e.body,
        attendees: e.attendees.map((a) => ({ email: a.email, role: a.role ?? "required", status: "needs-action" })),
        own_response: "organizer",
        reminder: e.reminder === null ? undefined : (e.reminder ?? 15),
        is_online_meeting: e.online_meeting ?? false,
        sensitivity: "normal",
        show_as: e.show_as ?? "busy",
        cancelled: false,
        is_organizer: true,
        allow_new_time_proposals: true,
        response_requested: true,
        transaction_id,
      };
      if (e.recurrence) {
        const made = mock.series.find((x) => x.master.account === account && x.master.transaction_id === transaction_id);
        const rule = made?.recurrence ?? { ...filled(e.recurrence, e.start.slice(0, 10)), start: e.start.slice(0, 10) };
        const master: CalendarEvent = made?.master ?? { ...event, kind: "series-master", recurrence: describeRecurrence(rule) };
        const series = made ?? { master, recurrence: rule };
        mock.eventCreates.push({ operation_id, account, transaction_id, event: master, series, occurrences: made ? [] : expandSeries(master, rule) });
        return { operation_id, transaction_id };
      }
      mock.eventCreates.push({ operation_id, account, transaction_id, event });
      return { operation_id, transaction_id };
    }
    case "event_get": {
      knownAccount(cmd, account);
      const id = String(args.event);
      const event = mock.events.find((e) => e.account === account && e.id === id) ?? mock.series.find((x) => x.master.account === account && x.master.id === id)?.master;
      if (!event) throw { kind: "not_found", code: -32602, message: `event.get: the daemon refused the call: ${account} has no event ${id} (-32602)` };
      const masterId = event.series_master_id ?? (event.kind === "series-master" ? event.id : null);
      const series = masterId ? mock.series.find((x) => x.master.account === account && x.master.id === masterId) : undefined;
      return {
        account,
        event: clone(event),
        ...(masterId ? { series: { master_id: masterId, summary: series?.master.summary, recurrence: series?.recurrence } } : {}),
      };
    }
    case "event_update":
    case "event_cancel":
    case "event_delete": {
      const params = cmd === "event_update" ? (args.params as EventUpdateParams) : null;
      const account = params ? params.account : String(args.account);
      const id = params ? params.event : String(args.event);
      knownAccount(cmd, account);
      const refuse = (message: string) => ({ kind: "protocol", code: -32602, message });
      const method = cmd.replace("_", ".");
      // An invitation mail the account organised is updated or cancelled
      // by mail, as the daemon does (PERSO-204); any other is only answered.
      const imip = id.startsWith("imip:");
      if (imip) {
        const mail = mock.events.find((e) => e.account === account && e.id === id);
        if (cmd === "event_delete") {
          throw refuse(`${id} is an invitation mail's event, which ${method} does not reach: its organizer cancels it (event.cancel) and an attendee answers it (event.respond)`);
        }
        if (!mail || !(mail.is_organizer || mail.own_response === "organizer")) {
          throw refuse(
            `${mail?.summary ?? id} was organised by ${mail?.organizer?.email ?? "someone else"}, not by ${account}: only its organizer changes or cancels it, and an invitation you were sent can only be answered (event.respond)`,
          );
        }
        if (mail.cancelled) throw refuse(`${mail.summary} is cancelled already; there is nothing left to change`);
      }
      const asked = (params ? params.scope : args.scope) as string | null | undefined;
      const named = mock.events.find((e) => e.account === account && e.id === id) ?? mock.series.find((x) => x.master.account === account && x.master.id === id)?.master;
      const removed = mock.removedEvents.find(
        (r) => r.account === account && r.id === id && `event_${r.kind}` === cmd && (asked == null || r.scope === asked),
      );
      if (!named && removed) {
        // The daemon's counted-as-done retry: the same call took the event
        // off the server and the cache already, so it settles with that
        // call's result and reaches the server no more.
        const operation_id = `fixture-change-${mock.nextEventChange++}`;
        mock.eventChanges.push({ operation_id, account, id, kind: removed.kind, event: null, retried: removed.result });
        return { operation_id };
      }
      if (!named) throw refuse(`${account} has no event ${id} (cancelled or deleted already, or not synced yet)`);
      if (asked != null && asked !== "occurrence" && asked !== "series") throw refuse(`"${asked}" is not a scope; use one of occurrence, series`);
      // The daemon's scope rules: an occurrence names its scope, a master is the series, a single event has none.
      let event = named;
      let scope: "occurrence" | "series" | null = null;
      if (named.kind === "series-master") {
        if (asked === "occurrence") throw refuse(`${named.summary} is a whole series; the occurrence scope names one of its occurrences`);
        scope = "series";
      } else if (named.kind === "occurrence" || named.kind === "exception" || named.series_master_id) {
        if (asked == null) throw refuse(`${named.summary} is one occurrence of a series: name the scope, occurrence or series`);
        scope = asked;
        if (scope === "series") {
          const master = mock.series.find((x) => x.master.account === account && x.master.id === named.series_master_id)?.master;
          if (!master) throw refuse(`mp has not read the series of ${named.summary} yet; try again after the next sync`);
          event = master;
        }
      } else if (asked === "occurrence") {
        throw refuse(`${named.summary} is not an occurrence of a series`);
      } else if (asked === "series") {
        throw refuse(`${named.summary} is not part of a series`);
      }
      const calendar = mock.calendars.find((c) => c.account === account && c.id === event.calendar);
      if (calendar && !calendar.can_edit && !imip) throw refuse(`The calendar ${calendar.name} of ${account} is read-only`);
      const organizer = event.is_organizer || event.own_response === "organizer";
      const meeting = event.attendees.length > 0;
      let changed: CalendarEvent | null = null;
      let kind: "update" | "cancel" | "delete";
      if (params) {
        kind = "update";
        const f = params.fields;
        const keys = Object.keys(f);
        const unsent = imip ? keys.filter((k) => !["summary", "start", "end", "duration", "zone", "all_day", "location", "body", "attendees"].includes(k)) : [];
        if (unsent.length > 0) {
          throw refuse(`${event.summary}: an invitation mail carries its summary, time, location, description and attendees, not ${unsent.join(", ")}`);
        }
        if (keys.length === 0) throw refuse("Nothing to change: name at least one field of the event");
        if (f.recurrence && scope !== "series") {
          throw refuse(
            scope === "occurrence"
              ? "An occurrence repeats by its series' rule; change the rule in the series scope"
              : `${event.summary} does not repeat, and mp cannot turn it into a series; create a recurring event instead`,
          );
        }
        if (!organizer && keys.some((k) => k !== "reminder" && k !== "show_as")) throw refuse("Only the organizer can change this event");
        if (f.body !== undefined && event.is_online_meeting) {
          throw refuse(`The description of ${event.summary} cannot be changed from mp yet: the server would drop its Teams join details; change it in Outlook`);
        }
        changed = clone(event);
        if (f.summary !== undefined) changed.summary = f.summary.trim();
        if (f.location !== undefined) changed.location = f.location?.trim() || undefined;
        if (f.body !== undefined) changed.body = f.body ?? undefined;
        if (f.reminder !== undefined) changed.reminder = f.reminder ?? undefined;
        if (f.show_as !== undefined) changed.show_as = f.show_as;
        if (f.online_meeting) changed.is_online_meeting = true;
        if (f.attendees) {
          changed.attendees = f.attendees.map((a) => ({
            email: a.email,
            role: a.role ?? "required",
            status: event.attendees.find((x) => x.email.toLowerCase() === a.email.toLowerCase())?.status ?? "needs-action",
          }));
        }
        if (f.start !== undefined && changed.time.kind === "timed" && !f.all_day) {
          const length = new Date(changed.time.end).getTime() - new Date(changed.time.start).getTime();
          const start = new Date(f.start);
          const end = f.end ? new Date(f.end) : new Date(start.getTime() + length);
          changed.time = { ...changed.time, start: start.toISOString(), end: end.toISOString() };
        }
        if (f.recurrence) changed.recurrence = describeRecurrence(f.recurrence);
        if (scope === "occurrence" && changed.kind === "occurrence") changed.kind = "exception";
      } else if (cmd === "event_cancel") {
        kind = "cancel";
        if (!organizer) throw refuse(`Only the organizer can cancel ${event.summary}; decline it instead`);
        if (!meeting) throw refuse(`${event.summary} invites nobody, so there is nobody to tell; delete it instead`);
        // An invitation mail stays on the agenda, tombstoned.
        if (imip) changed = { ...clone(event), cancelled: true };
      } else {
        kind = "delete";
        if (!event.cancelled && organizer && meeting) throw refuse(`${event.summary} is a meeting with attendees; cancel it to tell them`);
        if (!event.cancelled && !organizer && (event.organizer || meeting)) {
          throw refuse(`${event.summary} is a meeting you were invited to; decline it to tell the organizer`);
        }
      }
      const operation_id = `fixture-change-${mock.nextEventChange++}`;
      mock.eventChanges.push({ operation_id, account, id, kind, event: changed, scope, target: event.id, rule: params?.fields.recurrence });
      return { operation_id };
    }
    case "invite_source_open": {
      knownAccount(cmd, account);
      const rowId = Number(args.row_id);
      if (!findRow(account, rowId) && !(mock.calendar[account] ?? []).some((e) => e.row_id === rowId)) {
        throw refusedRow("message.ics", `no message has row_id ${rowId}`);
      }
      if (!(String(rowId) in mock.ics)) throw { kind: "not_found", message: "That event has no ics source in the store", code: null };
      const path = `/fixture/cache/renditions/invite-${account}-${rowId}.ics`;
      mock.editorOpens.push(path);
      const failure = mock.editorFailure;
      mock.editorFailure = null;
      if (failure) throw failure;
      return { editor: `code --wait '${path}'`, source: "probe", fixture: mock.editorFixture };
    }
    case "invite_get": {
      knownAccount(cmd, account);
      const rowId = Number(args.row_id);
      if (!findRow(account, rowId) && !(mock.calendar[account] ?? []).some((e) => e.row_id === rowId)) {
        throw refusedRow("message.invite", `no message has row_id ${rowId}`);
      }
      const event = inviteEvent(account, rowId);
      const eventId = fixtures.calendarServer.invites[account]?.[String(rowId)] ?? null;
      return event ? { event, event_id: eventId } : null;
    }
    case "invite_refusal": {
      const a = fixtures.accounts.find((x) => x.name === account);
      if (!a) throw { kind: "not_found", message: `account_unknown: ${account}`, code: null };
      return { account, refusal: a.backend === "graph" ? GRAPH_RSVP_REFUSAL : null };
    }
    case "send_invite": {
      knownAccount(cmd, account);
      const text = (k: string) => String(args[k] ?? "").trim();
      const refuse = (message: string) => ({ kind: "protocol", code: -32602, message });
      // The Rust layer's own checks, then the daemon's `plan_invite` order.
      if (!text("subject")) throw { kind: "protocol", code: null, message: "An invitation needs a subject" };
      if (!text("start")) throw { kind: "protocol", code: null, message: "An invitation needs a start" };
      const to = [...text("to").split(/[,;]/), ...text("cc").split(/[,;]/)].map((a) => a.trim()).filter(Boolean);
      if (to.length === 0) throw { kind: "protocol", code: null, message: "An invitation needs at least one recipient in To or Cc" };
      if (fixtures.accounts.find((x) => x.name === account)?.backend === "graph") throw refuse(GRAPH_INVITE_REFUSAL);
      if (text("end") && text("duration")) throw refuse("Provide exactly one of --end or --duration, not both");
      if (!text("end") && !text("duration")) throw refuse("An invite needs --end or --duration");
      const operation_id = `fixture-invite-${mock.nextInvite++}`;
      mock.invitesSent.push({ operation_id, account, subject: text("subject"), to: to.map((a) => a.replace(/^.*<([^>]+)>$/, "$1")) });
      return { operation_id };
    }
    case "contact_search": {
      knownAccount(cmd, account);
      const query = String(args.query ?? "");
      const needle = query.trim().toLowerCase();
      const rows = (mock.contacts[account] ?? [])
        .filter((c) => !needle || c.address.toLowerCase().includes(needle) || c.display_name.toLowerCase().includes(needle))
        .sort((a, b) => b.score - a.score)
        .slice(0, Number(args.limit ?? 20))
        .map((c) => ({ ...clone(c), recipient: formatRecipient(c.display_name, c.address) }));
      // fixture.rs's search answers no refused build; a test arms one here.
      const rebuild = mock.searchRebuildRefused;
      mock.searchRebuildRefused = null;
      return { account, query, contacts: rows, rebuild };
    }
    case "contact_rebuild": {
      knownAccount(cmd, account);
      const operation_id = `fixture-rebuild-${mock.nextRebuild++}`;
      mock.rebuilds.push({ operation_id, account });
      emitEnvelope("operation.progress", { operation_id, phase: "contacts", done: 0, total: null, message: account });
      return { operation_id };
    }
    case "contact_vcard_draft": {
      knownAccount(cmd, account);
      const address = String(args.address).trim();
      const display = String(args.display_name).trim();
      const label = display || address.split("@")[0];
      const stem = (display || address.split("@")[0]).toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "") || "contact";
      const dir = `/fixture/${account}/drafts/_vcards`;
      const taken = new Set(mock.vcards.map((v) => v.vcf));
      let vcf = `${dir}/${stem}.vcf`;
      for (let n = 1; taken.has(vcf); n++) vcf = `${dir}/${stem}-${n}.vcf`;
      const draft = writeDraft(
        account,
        { name: String(args.name), to: formatRecipient(display, address), cc: null, subject: `Contact: ${label}`, body: "" },
        null,
      );
      mock.draftAttachments[`${account}/${draft.id}`] = [vcf];
      mock.vcards.push({ account, id: draft.id, vcf });
      return { draft, vcf };
    }
    case "outbox_retry": {
      knownAccount(cmd, account);
      const rowId = Number(args.row_id);
      const row = mock.outbox[account]?.rows.find((r) => r.id === rowId);
      if (!row) throw { kind: "protocol", code: -32602, message: `send.outbox_retry: no outbox row ${rowId} (-32602)` };
      if (row.state !== "failed" && row.state !== "sent_pending_append") {
        throw { kind: "protocol", code: -32602, message: `outbox row ${rowId} is ${row.state}, and only a failed row can be retried` };
      }
      return { operation_id: `fixture-op-retry-${mock.nextRetry++}` };
    }
    case "outbox_discard": {
      knownAccount(cmd, account);
      const rowId = Number(args.row_id);
      const rows = mock.outbox[account]?.rows ?? [];
      const at = rows.findIndex((r) => r.id === rowId);
      if (at < 0) throw refusedRow("send.outbox_discard", `no outbox row ${rowId}`);
      const [row] = rows.splice(at, 1);
      emitEnvelope("state.invalidate", { resource: `outbox:${account}`, scope: { query: "counts" } });
      return { discarded: true, row_id: rowId, message_id: row.message_id, revision: mock.revision };
    }
    default:
      throw { kind: "internal", message: `the fixture backend does not answer ${cmd}` };
  }
}

const SETTING_KEYS = ["editor", "theme", "reader_mode", "editor_colors", "terminal_font_family", "terminal_font_size"];

function settingKey(key: unknown): string {
  const k = String(key);
  if (!SETTING_KEYS.includes(k)) {
    throw { kind: "not_found", message: `no desktop setting \`${k}\`; the settings are ${SETTING_KEYS.join(", ")}`, code: null };
  }
  return k;
}

function storeSetting(key: string, value: string | null): void {
  const v = value?.trim() ?? "";
  if (key === "theme" && v !== "" && !["dark", "light", "system"].includes(v)) {
    throw { kind: "setup", message: `the theme \`${v}\` is none of dark, light or system` };
  }
  if (key === "reader_mode" && v !== "" && !["html", "text"].includes(v)) {
    throw { kind: "setup", message: `the reader mode \`${v}\` is neither html nor text` };
  }
  if (key === "editor_colors" && v !== "" && !["app", "editor"].includes(v)) {
    throw { kind: "setup", message: `the editor colours \`${v}\` are neither app nor editor` };
  }
  // settings.rs `family_is_safe` and `size_is_valid`, as terminalFont.ts states them.
  const terminalRefusal = key === "terminal_font_family" ? familyRefusal(v) : key === "terminal_font_size" ? sizeRefusal(v) : null;
  if (terminalRefusal) throw { kind: "setup", message: terminalRefusal };
  if (v === "") mock.settings.delete(key);
  else mock.settings.set(key, v);
}

/** Whether a template's program is one of editor.rs's `TERMINAL_EDITORS`. */
function isTerminalEditor(template: string): boolean {
  const program = template.trim().split(/\s+/)[0] ?? "";
  return ["vi", "vim", "nvim", "hx", "helix", "nano", "pico", "micro", "kak", "joe", "ne", "mg", "ed"].includes(program.split("/").pop() ?? "");
}

/** What an `mpmsg` reader URL serves: the HTML rendition, or the stored text of a message without markup. */
export type ReaderDocument = { rendition: "html"; html: string } | { rendition: "text"; body: string | null };

/**
 * The document the reader scheme serves for `url` (src-tauri/src/reader.rs
 * `parse_target`): a message's `message.html`, its text when it has no HTML
 * part, or a draft's body as `draft.html` would render it. Null for a URL
 * that names nothing.
 */
export function readerDocument(url: string): ReaderDocument | null {
  const m = /^mpmsg:\/\/localhost\/([^/]+)\/(?:(\d+)|drafts\/([^/]+))$/.exec(url);
  if (!m) return null;
  const account = decodeURIComponent(m[1]);
  if (m[3] !== undefined) {
    try {
      return { rendition: "text", body: draftPreview(account, decodeURIComponent(m[3])).body };
    } catch {
      return null;
    }
  }
  const rowId = Number(m[2]);
  const hit = findRow(account, rowId);
  if (!hit) return null;
  const html = fixtures.html[String(rowId - mock.rowShift)];
  return html === undefined ? { rendition: "text", body: hit[1].body ?? null } : { rendition: "html", html };
}

/** The output Channel's side of a FakeBridge sink: frames as the Rust layer sends them. */
function channelSink(output: Channel<unknown>) {
  return {
    onOutput: (bytes: Uint8Array) => output.onmessage(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)),
    onExit: (exit: { code: number | null; signal: number | null }) => output.onmessage({ exit }),
  };
}

/** The `terminal_*` commands, over `mock.terminal`; null for any other command. */
function terminalAnswer(cmd: string, args: Record<string, unknown>): Promise<unknown> | null {
  const t = mock.terminal;
  switch (cmd) {
    case "terminal_spawn": {
      // terminal.rs `Scheme::parse`: the palette at spawn, dark or light.
      const theme = args.theme;
      if (theme !== "dark" && theme !== "light") {
        return Promise.reject({ kind: "protocol", message: `the theme \`${String(theme)}\` is neither dark nor light`, code: null });
      }
      const req = { account: String(args.account), id: String(args.id), path: String(args.path), cols: Number(args.cols), rows: Number(args.rows), theme } as const;
      return t.spawn(req, channelSink(args.output as Channel<unknown>));
    }
    // handoff.rs: the agent's session, a date other than YYYY-MM-DD refused.
    case "agent_spawn": {
      const theme = args.theme;
      if (theme !== "dark" && theme !== "light") {
        return Promise.reject({ kind: "protocol", message: `the theme \`${String(theme)}\` is neither dark nor light`, code: null });
      }
      const date = String(args.date);
      if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) {
        return Promise.reject({ kind: "protocol", message: `\`${date}\` is not a date of the form 2026-11-16`, code: null });
      }
      const req = { text: String(args.text), date, cols: Number(args.cols), rows: Number(args.rows), theme } as const;
      return t.spawnAgent(req, channelSink(args.output as Channel<unknown>));
    }
    case "terminal_write":
      return t.write(Number(args.session), String(args.data));
    case "terminal_resize":
      return t.resize(Number(args.session), Number(args.cols), Number(args.rows));
    case "terminal_kill":
      return t.kill(Number(args.session));
    default:
      return null;
  }
}

/**
 * The user's close of the window, as `@tauri-apps/api`'s `onCloseRequested`
 * plays it: the handler runs, and the window is destroyed unless it called
 * `preventDefault`. With no handler the window just closes.
 */
export async function requestClose(): Promise<void> {
  let prevented = false;
  await mock.closeHandler?.({ preventDefault: () => (prevented = true) });
  if (!prevented) mock.windowDestroyed = true;
}

/** The window `getCurrentWindow` answers: its close handler and its destruction land on `mock`. */
export const fixtureWindow = {
  onCloseRequested: async (handler: (event: { preventDefault(): void }) => void | Promise<void>) => {
    mock.closeHandler = handler;
    return () => {
      if (mock.closeHandler === handler) mock.closeHandler = null;
    };
  },
  destroy: async () => {
    mock.windowDestroyed = true;
  },
};

export const getCurrentWindow = () => fixtureWindow;

/** What stands for a password in a recorded call, as fixture.rs's `REDACTED`. */
export const REDACTED = "<redacted>";

/** The fields of a call that carry a password, recorded redacted as fixture.rs records them. */
const SECRET_ARGS: Record<string, string> = { config_probe: "password", config_set_password: "value" };

/** The startup commands the Tauri layer answers itself, which a slow daemon does not hold back (`mock.daemonDelayMs`). */
const TAURI_LOCAL = new Set(["subscribe_events", "connection_status", "version_info", "update_status", "setting_get", "setting_set"]);

export async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const secret = SECRET_ARGS[cmd];
  const recorded = args !== undefined && secret !== undefined && args[secret] !== undefined ? { ...args, [secret]: REDACTED } : args;
  mock.calls.push({ cmd, args: recorded });
  const observer = mock.callObserver;
  observer?.start(cmd);
  let result: unknown;
  try {
    if (mock.daemonDelayMs > 0 && !TAURI_LOCAL.has(cmd)) await new Promise((r) => setTimeout(r, mock.daemonDelayMs));
    const failure = mock.failing.get(cmd);
    if (failure !== undefined) throw failure;
    const t0 = performance.now();
    const answering = terminalAnswer(cmd, args ?? {}) ?? answer(cmd, args);
    observer?.computed?.(cmd, performance.now() - t0);
    result = await answering;
    const gate = mock.gates.get(cmd);
    if (gate) {
      mock.gates.delete(cmd);
      await gate;
    }
  } finally {
    observer?.end(cmd, result);
  }
  return result as T;
}

/** `@tauri-apps/api/path`'s `homeDir`: the mock's `~`. */
export async function homeDir(): Promise<string> {
  return MOCK_HOME;
}

/** `@tauri-apps/plugin-dialog`'s `open`: answers `mock.picked`, or rejects with `mock.pickerFailure`. */
export async function openPicker(options: Record<string, unknown> = {}): Promise<string | null> {
  mock.pickerCalls.push(options);
  if (mock.pickerFailure !== null) throw mock.pickerFailure;
  return mock.picked;
}

export async function listen<T>(event: string, handler: (e: { payload: T }) => void): Promise<UnlistenFn> {
  // A wrapper per registration, as Tauri's event id: the same handler listened twice is two registrations.
  const h = (e: { payload: unknown }) => handler(e as { payload: T });
  const set = mock.listeners.get(event) ?? new Set();
  set.add(h);
  mock.listeners.set(event, set);
  return () => {
    set.delete(h);
    if (set.size === 0 && mock.listeners.get(event) === set) mock.listeners.delete(event);
  };
}

export type UnlistenFn = () => void;

/** The URL the reader frame loads for an `mpmsg` document: the scheme as the Rust layer serves it. */
export const readerSrc = (url: string): string => url;
