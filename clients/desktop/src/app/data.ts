// The loaders: they watch the model for missing or stale answers and fetch
// them through the typed commands. Every answer carries the generation it was
// requested at, so an invalidation that lands mid-fetch triggers a refetch.

import { useEffect, useRef, type Dispatch } from "react";
import * as cmd from "@/lib/commands";
import { asGuiError, type GuiEvent } from "@/lib/gui-types";
import { onMailOpen, onMenu, onReminderOpen, subscribe } from "@/lib/events";
import type { Action } from "@/app/reducer";
import { accountNames, isStale, listsConversations, readerKey, type AppState } from "@/app/state";
import { refusalsWanted } from "@/app/rsvp";
import { viewerZone, viewRange } from "@/app/calendar";
import { CONTACT_LIMIT } from "@/app/contacts";
import { signaturesWanted } from "@/app/signatures";
import { credentialsWanted } from "@/app/health";
import { EMPTY_SEARCH_FORM } from "@/app/search";
import { bandWanted } from "@/app/notes";
import { reloadConfigIfChanged } from "@/app/settings";
import { readAhead } from "@/app/reducer";
import { cachedMeta } from "@/app/readerCache";
import { headersPace, whenIdle } from "@/app/readerPace";
import { joinRead } from "@/lib/inflight";

/**
 * The headers of a message, one read at a time: a move onto the message the
 * reader is reading ahead joins that read. The key carries the instance and
 * the cache's generation, so no read asked before a change is joined after it.
 */
function readMeta(s: AppState, account: string, rowId: number) {
  const instance = s.bootstrap?.instance_id ?? "";
  return joinRead(`message_html_meta:${instance}/${readerKey(account, rowId)}@${s.readerCache.gen}`, () => cmd.messageHtmlMeta(account, rowId));
}

/**
 * Subscribe once, read the connection and version, route menu items, and on
 * each return to the window reload config.toml if it was opened and changed.
 */
export function useBoot(dispatch: Dispatch<Action>, onMenuItem: (id: string) => void): void {
  const menuRef = useRef(onMenuItem);
  menuRef.current = onMenuItem;
  useEffect(() => {
    let live = true;
    const onEvent = (event: GuiEvent) => {
      if (live) dispatch({ type: "gui_event", event });
    };
    subscribe(onEvent).catch((e: unknown) => dispatch({ type: "error", error: asGuiError(e) }));
    cmd
      .connectionStatus()
      .then((status) => live && dispatch({ type: "connection_status", status }))
      .catch(() => {});
    // Tauri unlistens only once `listen` answered, so a remount's listener and the
    // first mount's overlap for a moment; `live` keeps a menu item from running twice.
    const unlisten = onMenu((id) => {
      if (live) menuRef.current(id);
    }).catch(() => undefined);
    const unlistenReminder = onReminderOpen((target) => {
      if (live) dispatch({ type: "reminder_open", ...target });
    }).catch(() => undefined);
    const unlistenMail = onMailOpen((target) => {
      if (live) dispatch({ type: "mail_open", account: target.account });
    }).catch(() => undefined);
    // Open config.toml does not wait for the editor, so coming back to the
    // window is when an edit is picked up (PERSO-325).
    const onFocus = () => void reloadConfigIfChanged(dispatch);
    window.addEventListener("focus", onFocus);
    return () => {
      live = false;
      window.removeEventListener("focus", onFocus);
      void unlisten.then((f) => f?.());
      void unlistenReminder.then((f) => f?.());
      void unlistenMail.then((f) => f?.());
    };
  }, [dispatch]);
}

/**
 * What the loaders read: each value one of their effects depends on, so the
 * component that runs them, compared entry by entry (app/store.tsx), renders
 * only when a load may be due, not on a status tick or a toast.
 */
export function dataDeps(s: AppState) {
  const view = s.view;
  const calendarView = view === "calendar" ? s.calendarView : null;
  const contactsAccount = view === "contacts" ? (s.contactsView?.account ?? null) : null;
  const names = accountNames(s);
  const signaturesAccount = signaturesWanted(s);
  const band = bandWanted(s);
  const { account, mailbox, message } = s.selection;
  const meta = view === "mail" && s.reader.meta?.invite ? s.reader.meta : null;
  const inviteKey = meta ? readerKey(meta.account, meta.row_id) : null;
  return {
    connState: s.connection.state,
    instance: s.bootstrap?.instance_id,
    hasBootstrap: s.bootstrap !== null,
    accounts: s.accounts,
    names: names.join("\u0000"),
    mailboxes: s.mailboxes,
    outbox: s.outbox,
    calendarView,
    calendar: s.calendar,
    calendars: s.calendars,
    reminders: s.reminders,
    contactsAccount,
    contactsQuery: s.contactsView?.query ?? "",
    contacts: contactsAccount ? s.contacts[contactsAccount] : undefined,
    configWanted: view === "settings" || s.overlay === "account_wizard" || (s.bootstrap !== null && names.length === 0),
    config: s.config,
    credentialsRead: credentialsWanted(s),
    credentials: s.credentials,
    signaturesAccount,
    signatures: signaturesAccount ? s.signatures[signaturesAccount] : undefined,
    blockedOpen: s.overlay === "blocked_senders",
    blocked: s.blockedSenders,
    notesOpen: s.overlay === "notes",
    notes: s.notes,
    bandSelector: band?.selector,
    bandGen: band?.gen,
    account,
    mailbox,
    messages: s.messages,
    grouped: listsConversations(s, account, mailbox),
    expanded: s.expanded,
    message,
    reader: s.reader,
    readerAhead: s.readerAhead,
    meta,
    inviteKey,
    invite: inviteKey ? s.invites[inviteKey] : undefined,
    refusals: refusalsWanted(s).join("\u0000"),
    search: s.search,
  };
}

export type DataDeps = ReturnType<typeof dataDeps>;

/** Refresh version_info whenever the connection state moves. */
export function useVersionInfo({ connState, instance }: DataDeps, dispatch: Dispatch<Action>): void {
  useEffect(() => {
    let live = true;
    cmd
      .versionInfo()
      .then((info) => live && dispatch({ type: "version_info", info }))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [connState, instance, dispatch]);
}

/**
 * Starts the loads `d` (dataDeps) calls for; `getState` reads, at the time of
 * a request, what a request records without waiting on.
 */
export function useDataSync(d: DataDeps, getState: () => AppState, dispatch: Dispatch<Action>): void {
  const inflight = useRef(new Set<string>());

  function run(tag: string, job: () => Promise<void>) {
    if (inflight.current.has(tag)) return;
    inflight.current.add(tag);
    void job().finally(() => inflight.current.delete(tag));
  }

  const { hasBootstrap, accounts, names, mailboxes, outbox, calendarView, calendar, calendars, reminders } = d;

  // Accounts.
  useEffect(() => {
    if (!hasBootstrap || !isStale(accounts)) return;
    const gen = accounts.gen;
    run(`accounts@${gen}`, () =>
      cmd
        .listAccounts()
        .then((list) => dispatch({ type: "accounts_loaded", gen, accounts: list }))
        .catch((e: unknown) => dispatch({ type: "accounts_failed", gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, accounts, dispatch]);

  // Mailboxes, per account.
  useEffect(() => {
    if (!hasBootstrap) return;
    for (const account of names ? names.split("\u0000") : []) {
      const l = mailboxes[account];
      const gen = l ? l.gen : 1;
      if (l && !isStale(l)) continue;
      run(`mailboxes:${account}@${gen}`, () =>
        cmd
          .listMailboxes(account)
          .then((listing) => dispatch({ type: "mailboxes_loaded", account, gen, listing }))
          .catch((e: unknown) =>
            dispatch({ type: "mailboxes_failed", account, gen, error: asGuiError(e) }),
          ),
      );
    }
  }, [hasBootstrap, names, mailboxes, dispatch]);

  // Each outbox this window reads: created on the first open of the view
  // or the first `state.invalidate` of `outbox:<account>`, and stale again
  // on the next one and on every bootstrap.
  useEffect(() => {
    if (!hasBootstrap) return;
    for (const [account, l] of Object.entries(outbox)) {
      if (!isStale(l)) continue;
      const gen = l.gen;
      run(`outbox:${account}@${gen}`, () =>
        cmd
          .outboxList(account)
          .then((listing) => dispatch({ type: "outbox_loaded", account, gen, listing }))
          .catch((e: unknown) => dispatch({ type: "outbox_failed", account, gen, error: asGuiError(e) })),
      );
    }
  }, [hasBootstrap, outbox, dispatch]);

  // The events of the days the Calendar view shows, and the calendars, only
  // while it shows: what went stale behind another view is read when the
  // view comes back. A move to other days is a new generation, so the
  // answer carries the days it was asked for.
  const range = calendarView ? viewRange(calendarView) : null;
  useEffect(() => {
    if (!hasBootstrap || !range || !isStale(calendar)) return;
    const gen = calendar.gen;
    const { start, end, days } = range;
    run(`calendar:${days}@${gen}`, () =>
      cmd
        .calendarView(start, end, viewerZone())
        .then((result) => dispatch({ type: "calendar_loaded", gen, load: { days, result } }))
        .catch((e: unknown) => dispatch({ type: "calendar_failed", gen, error: asGuiError(e) })),
    );
    // `range` is keyed by its days.
  }, [hasBootstrap, range?.days, calendar, dispatch]);
  const calendarShown = calendarView !== null;
  useEffect(() => {
    if (!hasBootstrap || !calendarShown || !isStale(calendars)) return;
    const gen = calendars.gen;
    run(`calendars@${gen}`, () =>
      cmd
        .calendarList()
        .then((list) => dispatch({ type: "calendars_loaded", gen, calendars: list }))
        .catch((e: unknown) => dispatch({ type: "calendars_failed", gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, calendarShown, calendars, dispatch]);

  // The waiting calendar reminders, whatever the view: the banner lists them
  // over every view, read at each bootstrap and each
  // `calendar.reminders_changed`.
  useEffect(() => {
    if (!hasBootstrap || !isStale(reminders)) return;
    const gen = reminders.gen;
    run(`reminders@${gen}`, () =>
      cmd
        .calendarReminders()
        .then((list) => dispatch({ type: "reminders_loaded", gen, reminders: list }))
        .catch((e: unknown) => dispatch({ type: "reminders_failed", gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, reminders, dispatch]);

  // The contacts the Contacts view shows, and only while it shows, for the
  // view's query; a list that went stale behind another view is read when
  // the view comes back.
  const { contactsAccount, contactsQuery, contacts } = d;
  useEffect(() => {
    if (!hasBootstrap || !contactsAccount || !contacts || !isStale(contacts)) return;
    const gen = contacts.gen;
    const account = contactsAccount;
    run(`contacts:${account}@${gen}`, () =>
      cmd
        .contactSearch(account, contactsQuery, CONTACT_LIMIT)
        .then((search) => dispatch({ type: "contacts_loaded", account, gen, search }))
        .catch((e: unknown) => dispatch({ type: "contacts_failed", account, gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, contactsAccount, contactsQuery, contacts, dispatch]);

  // The daemon's configuration, while the Settings view shows: read on
  // every open and again after each `config.changed`. With no account at
  // all it is read too, since its `absent` state is what shows the
  // first-run screen (`needsSetup`); the account wizard reads it to pick
  // `config_init` over `config_add_account`.
  const { configWanted, config } = d;
  useEffect(() => {
    if (!hasBootstrap || !configWanted || !isStale(config)) return;
    const gen = config.gen;
    run(`config@${gen}`, () =>
      cmd
        .configGet()
        .then((snapshot) => dispatch({ type: "config_loaded", gen, snapshot }))
        .catch((e: unknown) => dispatch({ type: "config_failed", gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, configWanted, config, dispatch]);

  // Whether each account's passwords and token are stored and whether the
  // server rejected a login, while the Settings view shows or an account's
  // check is up: stale with the configuration, after a stored password,
  // after a sign-in and with each account check (PERSO-296).
  const { credentialsRead, credentials } = d;
  useEffect(() => {
    if (!hasBootstrap || !credentialsRead || !isStale(credentials)) return;
    const gen = credentials.gen;
    run(`credentials@${gen}`, () =>
      cmd
        .accountCredentials()
        .then((answer) => dispatch({ type: "credentials_loaded", gen, credentials: answer }))
        .catch((e: unknown) => dispatch({ type: "credentials_failed", gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, credentialsRead, credentials, dispatch]);

  // The signature listing the Signatures dialog or the new-draft wizard
  // shows, and only while one of them is open: a listing that went stale
  // behind a closed one is read when it opens again.
  const { signaturesAccount, signatures } = d;
  useEffect(() => {
    if (!hasBootstrap || !signaturesAccount || !signatures || !isStale(signatures)) return;
    const gen = signatures.gen;
    const account = signaturesAccount;
    run(`signatures:${account}@${gen}`, () =>
      cmd
        .signatureList(account)
        .then((listing) => dispatch({ type: "signatures_loaded", account, gen, listing }))
        .catch((e: unknown) => dispatch({ type: "signatures_failed", account, gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, signaturesAccount, signatures, dispatch]);

  // The blocked senders, read while their dialog is open (PERSO-261); an
  // event or a block's answer replaces the list without a read.
  const { blockedOpen, blocked } = d;
  useEffect(() => {
    if (!hasBootstrap || !blockedOpen || !isStale(blocked)) return;
    const gen = blocked.gen;
    run(`blocked_senders@${gen}`, () =>
      cmd
        .senderList()
        .then((listed) => dispatch({ type: "blocked_senders_loaded", gen, entries: listed.entries }))
        .catch((e: unknown) => dispatch({ type: "blocked_senders_failed", gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, blockedOpen, blocked, dispatch]);

  // The notes, read while their list is open (PERSO-315); a `note.changed`
  // replaces the list without a read.
  const { notesOpen, notes } = d;
  useEffect(() => {
    if (!hasBootstrap || !notesOpen || !isStale(notes)) return;
    const gen = notes.gen;
    run(`notes@${gen}`, () =>
      cmd
        .noteList()
        .then((listed) => dispatch({ type: "notes_loaded", gen, notes: listed.notes }))
        .catch((e: unknown) => dispatch({ type: "notes_failed", gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, notesOpen, notes, dispatch]);

  // The note on the mail the reader shows, its band above the body: read
  // for each selector the reader shows, and again after every `note.changed`.
  const { bandSelector, bandGen } = d;
  useEffect(() => {
    if (!hasBootstrap || bandSelector === undefined || bandGen === undefined) return;
    const selector = bandSelector;
    const gen = bandGen;
    run(`band:${selector}@${gen}`, () =>
      cmd
        .noteGet(selector)
        .then((lookup) => dispatch({ type: "note_band_loaded", selector, gen, note: lookup.note }))
        // A band that did not read shows nothing: the note is the list's too.
        .catch(() => dispatch({ type: "note_band_loaded", selector, gen, note: null })),
    );
  }, [hasBootstrap, bandSelector, bandGen, dispatch]);

  // The selected mailbox's list.
  // The answer carries the list generation it was asked at, so a reload that
  // started before an optimistic mutation is dropped when it lands.
  const { account, mailbox, messages, grouped } = d;
  useEffect(() => {
    if (!hasBootstrap || !account || !mailbox || messages.key === null || !isStale(messages)) return;
    const key = messages.key;
    const gen = messages.gen;
    const lgen = getState().listGen[key] ?? 0;
    if (!grouped) {
      run(`messages:${key}@${gen}`, () =>
        cmd
          .listMessages(account, mailbox)
          .then((list) => dispatch({ type: "messages_loaded", key, gen, lgen, list }))
          .catch((e: unknown) => dispatch({ type: "messages_failed", key, gen, error: asGuiError(e) })),
      );
      return;
    }
    // A conversation list is read again on any change in the account
    // (ticket 0142), so the reads are coalesced: one in flight, and one owed when
    // the list went stale meanwhile, which this effect starts once the
    // answer lands and the list is still stale. The tag is cleared before
    // the answer is dispatched, so the re-run that answer causes can start it.
    const tag = `conversations:${key}`;
    if (inflight.current.has(tag)) return;
    inflight.current.add(tag);
    cmd.listMessages(account, mailbox, true).then(
      (list) => {
        inflight.current.delete(tag);
        dispatch({ type: "messages_loaded", key, gen, lgen, list });
      },
      (e: unknown) => {
        inflight.current.delete(tag);
        dispatch({ type: "messages_failed", key, gen, error: asGuiError(e) });
      },
    );
  }, [hasBootstrap, account, mailbox, messages, grouped, getState, dispatch]);

  // The expansions under conversation rows (ticket 0142): each one stale is read
  // through the `latest` its row last listed, in the listed mailbox.
  const expanded = d.expanded;
  const listKeyNow = messages.key;
  useEffect(() => {
    if (!hasBootstrap || !account || !mailbox || !grouped || listKeyNow === null) return;
    for (const [thread_id, e] of Object.entries(expanded)) {
      if (!isStale(e)) continue;
      const gen = e.gen;
      const key = listKeyNow;
      run(`thread:${key}:${thread_id}@${gen}`, () =>
        cmd
          .messageThread(account, e.row_id, mailbox)
          .then((thread) => dispatch({ type: "thread_loaded", key, thread_id, gen, thread }))
          .catch((e: unknown) => dispatch({ type: "thread_failed", key, thread_id, gen, error: asGuiError(e) })),
      );
    }
  }, [hasBootstrap, account, mailbox, grouped, listKeyNow, expanded, dispatch]);

  // The reader: the headers of a verified selection, which the reader's
  // cache did not hold (the reducer shows those at once). The body is the
  // `mpmsg` document the reader's iframe loads by itself. The read waits out
  // a burst of moves (src/app/readerPace.ts), and one a later move replaced
  // still fills the cache but no longer the reader.
  const { message, reader } = d;
  useEffect(() => {
    if (!hasBootstrap || !account || !message || !message.verified) return;
    const key = readerKey(account, message.row_id);
    // Every selection change marks the pace, a move the cache served included,
    // or the move after it would look like one after a pause.
    headersPace.delay(key);
    if (reader.key === key && !isStale(reader.load)) return;
    const gen = reader.load.gen;
    const rowId = message.row_id;
    let live = true;
    const cancel = headersPace.paced(key, () => {
      const s = getState();
      const cacheGen = s.readerCache.gen;
      readMeta(s, account, rowId).then(
        (meta) => dispatch(live ? { type: "reader_loaded", key, gen, cacheGen, meta } : { type: "reader_prefetched", key, cacheGen, meta }),
        (e: unknown) => {
          if (live) dispatch({ type: "reader_failed", key, gen, error: asGuiError(e) });
        },
      );
    });
    return () => {
      live = false;
      cancel();
    };
  }, [hasBootstrap, account, message, reader, getState, dispatch]);

  // Read ahead: once the reader shows the selection and the app is idle,
  // the headers of the next row the way the cursor last moved, so the next
  // move shows them at once. Each neighbour is read ahead once per shown
  // message: a list reload unverifies the selection until the new list finds
  // it again, and the event behind it (a sync tick) may have dropped the
  // neighbour from the cache, which a move would then read anyway.
  const shownKey =
    account && message?.verified && reader.meta !== null && !isStale(reader.load) && reader.key === readerKey(account, message.row_id)
      ? reader.key
      : null;
  const ahead = d.readerAhead;
  const readAheadDone = useRef<string | null>(null);
  useEffect(() => {
    if (!hasBootstrap || !shownKey) return;
    return whenIdle(() => {
      const s = getState();
      const next = readAhead(s);
      if (!next) return;
      const key = readerKey(next.account, next.rowId);
      const pair = `${shownKey}>${key}`;
      if (readAheadDone.current === pair) return;
      readAheadDone.current = pair;
      if (cachedMeta(s.readerCache, key) || s.reader.key === key) return;
      const cacheGen = s.readerCache.gen;
      readMeta(s, next.account, next.rowId).then(
        (meta) => dispatch({ type: "reader_prefetched", key, cacheGen, meta }),
        () => {},
      );
    });
  }, [hasBootstrap, shownKey, ahead, getState, dispatch]);

  // The reader's invitation card, while the reader shows that invitation:
  // created by `reader_loaded`, stale again with the account's calendar.
  const { meta, inviteKey, invite } = d;
  useEffect(() => {
    if (!hasBootstrap || !meta || !inviteKey || !invite || !isStale(invite)) return;
    const gen = invite.gen;
    const key = inviteKey;
    const { account, row_id: rowId } = meta;
    run(`invite:${key}@${gen}`, () =>
      cmd
        .inviteGet(account, rowId)
        .then((card) => dispatch({ type: "invite_loaded", key, gen, card }))
        .catch((e: unknown) => dispatch({ type: "invite_failed", key, gen, error: asGuiError(e) })),
    );
  }, [hasBootstrap, meta, inviteKey, invite, dispatch]);

  // The account whose Graph refusal the New invitation form needs, once.
  const refusals = d.refusals;
  useEffect(() => {
    if (!hasBootstrap || !refusals) return;
    for (const account of refusals.split("\u0000")) {
      run(`refusal:${account}`, () =>
        cmd
          .inviteRefusal(account)
          .then((answer) => dispatch({ type: "invite_refusal_loaded", account, refusal: answer.refusal }))
          // A probe that failed says nothing: the daemon still refuses the send itself.
          .catch(() => dispatch({ type: "invite_refusal_loaded", account, refusal: null })),
      );
    }
  }, [hasBootstrap, refusals, dispatch]);

  useSearchSync(d.search, dispatch);
}

/**
 * Runs what the search state asks for: the local query, the server start,
 * and the cancel of a server search the user walked away from (a new query,
 * Escape, another mailbox) while it still ran.
 */
function useSearchSync(search: AppState["search"], dispatch: Dispatch<Action>): void {
  const current = useRef(search);
  current.current = search;

  const want =
    search && search.status === "searching"
      ? {
          mode: search.mode,
          seq: search.seq,
          account: search.account,
          query: search.query,
          mailbox: search.mailbox,
          chain: search.chain,
          order: search.order,
        }
      : null;
  const wantKey = want ? `${want.mode}:${want.seq}` : null;
  const exclude =
    search && search.mode === "server" && search.status === "searching"
      ? search.hits.flatMap((h) => (h.message_id === null ? [] : [h.message_id]))
      : [];
  const excludeRef = useRef(exclude);
  excludeRef.current = exclude;

  const started = useRef<string | null>(null);
  useEffect(() => {
    if (!want || started.current === wantKey) return;
    started.current = wantKey;
    const { mode, seq, account, query, mailbox, chain, order } = want;
    if (mode === "local") {
      cmd
        .searchLocal({ account, query, ...(mailbox ? { mailbox } : {}), order })
        .then(({ hits, order: echoed }) => dispatch({ type: "search_local_loaded", seq, hits, order: echoed }))
        .catch(async (e: unknown) => {
          const error = asGuiError(e);
          // A query the store's index cannot answer (`to:diyan` typed in
          // the header's field) is refused as a bad parameter; the same
          // parser says whether that is why, and the server runs it. A
          // query that does not parse (`from: borrmann`) ends the search
          // with the parser's own lines, the TUI's words for it.
          if (!chain && error.kind === "protocol" && error.code === -32602) {
            const plan = await cmd.searchQuery({ ...EMPTY_SEARCH_FORM, keywords: query }).catch(() => null);
            if (plan?.kind === "query" && !plan.local) {
              return dispatch({ type: "search_local_rerouted", seq, mailbox: plan.in_mailbox });
            }
            if (plan?.kind === "invalid") {
              return dispatch({ type: "search_local_failed", seq, error: { ...error, message: plan.message } });
            }
          }
          dispatch({ type: "search_local_failed", seq, error });
        });
      return;
    }
    const ids = excludeRef.current;
    cmd
      .searchServerStart({
        account,
        query,
        ...(mailbox ? { mailboxes: [mailbox] } : {}),
        order,
        ...(ids.length ? { exclude_message_ids: ids } : {}),
      })
      .then(({ operation_id }) => {
        const now = current.current;
        if (!now || now.seq !== seq || now.mode !== "server") {
          // Superseded before it answered: nobody will read its hits.
          void cmd.searchServerCancel(operation_id).catch(() => {});
          return;
        }
        dispatch({ type: "search_server_started", seq, operation_id });
      })
      .catch((e: unknown) => dispatch({ type: "search_server_failed", seq, error: asGuiError(e) }));
    // `want` is keyed by wantKey: its fields do not change under one key.
  }, [wantKey, dispatch]);

  // A running operation the search no longer shows is cancelled.
  const running = search && search.status === "running" ? search.operationId : null;
  const shownOp = search?.operationId ?? null;
  const prev = useRef<string | null>(null);
  useEffect(() => {
    const was = prev.current;
    prev.current = running;
    if (was && was !== running && was !== shownOp) {
      void cmd.searchServerCancel(was).catch(() => {});
    }
  }, [running, shownOp]);
}
