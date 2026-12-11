// Search: the hit shapes and the reducer's search transitions. Local search
// is one `search_local` answer; a server search is an operation whose hits
// stream as `message.server_hit` events and which ends with
// `operation.finished`, or with `operation_settled` / `operation_dropped`
// when a re-bootstrap re-queried it (docs/rust-layer.md, "The event stream").

import type { Dispatch } from "react";
import type { FetchOutcome, LocalSearchHit, SearchForm } from "@/lib/gui-types";
import { pushNotice } from "@/app/pending";
import { withNotice } from "@/app/activity";
import type { Action } from "@/app/reducer";
import * as cmd from "@/lib/commands";
import { asGuiError } from "@/lib/gui-types";
import type {
  OperationFinishedPayload,
  OperationStatus,
  SearchOrder,
  ServerHitPayload,
  ServerSearchHit,
  ServerSearchSettled,
} from "@/protocol/types";
import {
  type AppState,
  type MessageRef,
  type SearchFormState,
  type SearchHit,
  type SearchScope,
  type SearchSignal,
  type SearchState,
} from "@/app/state";

export function localHit(account: string, h: LocalSearchHit): SearchHit {
  return {
    key: `${h.mailbox}\u0000${h.message_id}`,
    account,
    mailbox: h.mailbox,
    message_id: h.message_id,
    row_id: h.id,
    uid: h.uid,
    selector: h.selector,
    from: h.from,
    subject: h.subject,
    date_display: h.date_display,
    date_sort: h.date_sort,
    flags: h.flags,
    has_attachments: h.has_attachments,
    is_invite: h.is_invite,
    origin: "local",
    seq: null,
    source: null,
  };
}

/** A streamed server hit, `seq` its place in the stream (PERSO-273). */
export function serverHit(h: ServerSearchHit, seq: number | null = null): SearchHit {
  return {
    key: `${h.mailbox}\u0000${h.message_id}`,
    account: h.account,
    mailbox: h.mailbox,
    message_id: h.message_id,
    row_id: h.row_id,
    uid: null,
    selector: h.selector,
    from: h.from ?? "",
    subject: h.subject ?? "",
    date_display: h.date_display ?? "",
    date_sort: h.date_sort ?? "",
    flags: h.flags,
    has_attachments: h.has_attachments,
    is_invite: h.is_invite,
    origin: "server",
    seq,
    source: {
      from: h.from ?? "",
      to: h.to ?? "",
      cc: h.cc,
      reply_to: h.reply_to,
      subject: h.subject ?? "",
      message_id: h.message_id,
      date_display: h.date_display ?? "",
      body_text: h.body_text ?? "",
      html_body: h.html_body,
    },
  };
}

/** A hit the reader can open: the store holds a row for it. */
export function isOpenable(h: SearchHit): boolean {
  return h.row_id !== null && h.selector !== null && h.message_id !== null;
}

/** The hits the reader can open: those the store holds a row for. */
export function openableHits(search: SearchState): Omit<MessageRef, "verified">[] {
  return search.hits.flatMap((h) =>
    h.row_id !== null && h.selector !== null && h.message_id !== null
      ? [{ row_id: h.row_id, message_id: h.message_id, selector: h.selector }]
      : [],
  );
}

export function isLive(search: SearchState | null): boolean {
  return search !== null && (search.status === "searching" || search.status === "running");
}

/**
 * What a run searches beyond its query: the account (else the shown
 * search's, else the selection's), one mailbox (else the shown search's when
 * the query is the same, else the whole account), whether a server leg
 * follows the local pass, and the form it came from.
 */
export type SearchRun = { account?: string; mailbox?: string | null; chain?: boolean; form?: SearchFormState | null };

// ---------------------------------------------------------------------------
// The order of the hits (PERSO-273): newest first by default, oldest first or
// best match first on request. The daemon sorts each pass; the client keeps
// its orders, merges the two passes by date under newest and oldest first,
// and names the order it echoed.
// ---------------------------------------------------------------------------

/** The orders, in the order `S` and the results header's button cycle them. */
export const SEARCH_ORDERS: readonly SearchOrder[] = ["newest", "oldest", "relevance"];

/** What a listing says its hits are in, the words of `mp mail search` and the TUI. */
export const ORDER_WORDS: Record<SearchOrder, string> = {
  newest: "newest first",
  oldest: "oldest first",
  relevance: "best match first",
};

/** The order after `order` in the cycle. */
export function nextOrder(order: SearchOrder): SearchOrder {
  return SEARCH_ORDERS[(SEARCH_ORDERS.indexOf(order) + 1) % SEARCH_ORDERS.length];
}

/**
 * What the results header says the hits are in: the order the daemon echoed
 * for each pass that listed hits. Two passes that echoed the same date order
 * are one list merged in it, which reads plainly "newest first"; when the two
 * differ the server's hits follow the local pass's, and the label says so,
 * the local pass's order first. Null when neither listed a hit. The TUI's
 * `search_order_label`.
 */
export function searchOrderLabel(echoed: SearchState["echoed"]): string | null {
  const { local, server } = echoed;
  if (local && server && local !== server) return `${ORDER_WORDS[local]}, then the server's ${ORDER_WORDS[server]}`;
  const one = local ?? server;
  return one ? ORDER_WORDS[one] : null;
}

/** The `order` an answer echoes; a daemon from before PERSO-273 echoes none and ranks, which reads as relevance. */
function echoedOrder(order: unknown): SearchOrder {
  return typeof order === "string" && (SEARCH_ORDERS as readonly string[]).includes(order) ? (order as SearchOrder) : "relevance";
}

/**
 * The order every search asks for from now on, and the shown search run
 * again in it: the local pass, chained to the server leg when one followed
 * it, or the server leg alone when it ran alone, over the same scope.
 */
export function orderSearch(s: AppState, order: SearchOrder): AppState {
  return rerunSearch({ ...s, searchOrder: order });
}

/**
 * The shown search run again in the current order, over the same scope: the
 * local pass, chained to the server leg when one followed it, or the server
 * leg alone when it ran alone. A rollback runs it again (PERSO-286): the
 * move's `state.remove` dropped the hit it named, and the rollback put the
 * message back where the hit listed it. The TUI's `rerun_last_search`.
 */
export function rerunSearch(s: AppState): AppState {
  const search = s.search;
  if (!search) return s;
  const run = { account: search.account, mailbox: search.mailbox, form: search.form };
  // A local pass that listed hits echoed its order, so a server search whose
  // local hits a `state.remove` all dropped still reruns from the store.
  const ranAlone = search.echoed.local === null && !search.hits.some((h) => h.origin === "local");
  if (search.mode === "server" && ranAlone) {
    return startSearch(s, "server", search.query, run);
  }
  return startSearch(s, "local", search.query, { ...run, chain: search.mode === "server" || search.chain });
}

/** The order a server search applies: a mail server gives no score, so relevance is answered newest first. `SearchOrder::on_server`. */
export function onServer(order: SearchOrder): SearchOrder {
  return order === "relevance" ? "newest" : order;
}

/**
 * Two wire `date_sort` keys in `order`, an empty key (a `Date:` that did not
 * parse) last either way: the daemon's comparator, `SearchOrder::by_date_sort`.
 */
export function byDateSort(order: SearchOrder, a: string, b: string): number {
  if (a === "" || b === "") return (a === "" ? 1 : 0) - (b === "" ? 1 : 0);
  const cmp = a < b ? -1 : a > b ? 1 : 0;
  return order === "oldest" ? cmp : -cmp;
}

/**
 * The date order the server's hits merge into the local pass's in, `server`
 * the order the server answers and `local` the one the local pass echoed,
 * null when it listed no hit; null under relevance or two different orders,
 * where the server's hits follow the local pass's. `SearchOrder::date_merge`.
 */
export function dateMerge(server: SearchOrder, local: SearchOrder | null): SearchOrder | null {
  return server !== "relevance" && (local === null || local === server) ? server : null;
}

/**
 * Where a hit dated `dateSort` goes in `run`, a list already in `order`:
 * after every hit dated before it or the same, which is where the settle's
 * merge puts it. `SearchOrder::date_position`.
 */
export function datePosition<T>(order: SearchOrder, run: readonly T[], dateSort: string, dateOf: (hit: T) => string): number {
  let lo = 0;
  let hi = run.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (byDateSort(order, dateOf(run[mid]), dateSort) <= 0) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/**
 * The one list a settled search shows: the local pass's hits in the store's
 * order, and the streamed server hits, each with its `seq`, in the settle's
 * `hit_order`, a hit it does not name (an older daemon's) after the named
 * ones in the order it arrived. Under newest and oldest first, when the local
 * pass echoed the settle's order or listed nothing, the two runs are merged
 * on `date_sort` with the daemon's comparator, a tie to the local hit, so a
 * server-only hit (usually today's unsynced mail) is not listed under older
 * local ones; otherwise the server's follow the local pass's.
 * `ServerSearchSettled::arrange_after`.
 */
export function arrangeAfter<T>(
  settled: { order: SearchOrder; hitOrder: unknown },
  localOrder: SearchOrder | null,
  local: readonly T[],
  server: readonly (readonly [number | null, T])[],
  dateOf: (hit: T) => string,
): T[] {
  const named = Array.isArray(settled.hitOrder) ? settled.hitOrder : [];
  const rank = new Map<unknown, number>(named.map((seq, at) => [seq, at]));
  const at = (seq: number | null) => (seq === null ? Number.MAX_SAFE_INTEGER : (rank.get(seq) ?? Number.MAX_SAFE_INTEGER));
  // `sort` is stable, so the hits the order does not name keep their arrival order.
  const arranged = [...server].sort((a, b) => at(a[0]) - at(b[0])).map(([, hit]) => hit);
  const order = dateMerge(settled.order, localOrder);
  if (order === null) return [...local, ...arranged];
  const merged: T[] = [];
  let l = 0;
  let s = 0;
  while (l < local.length || s < arranged.length) {
    const fromLocal = s >= arranged.length || (l < local.length && byDateSort(order, dateOf(local[l]), dateOf(arranged[s])) <= 0);
    merged.push(fromLocal ? local[l++] : arranged[s++]);
  }
  return merged;
}

/** A settled server search's hits as the list shows them, `arrangeAfter` over the search's own hits. The TUI's `arrange_server_hits`. */
function arrange(search: SearchState, settled: { order: SearchOrder; hitOrder: unknown }): SearchHit[] {
  const local = search.hits.filter((h) => h.origin === "local");
  const server = search.hits.filter((h) => h.origin === "server").map((h) => [h.seq, h] as const);
  return arrangeAfter(settled, search.echoed.local, local, server, (h) => h.date_sort);
}

/** Start a run: a new query, or the server leg of the one shown. */
export function startSearch(s: AppState, mode: "local" | "server", query: string, run: SearchRun = {}): AppState {
  const account = run.account ?? s.search?.account ?? s.selection.account;
  const q = query.trim();
  if (!account || !q) return s;
  const prev = s.search;
  // The same query again (the header's server button over a form search)
  // keeps the scope and the form it was run with.
  const same = prev !== null && prev.account === account && prev.query === q;
  const mailbox = run.mailbox !== undefined ? run.mailbox : same ? prev.mailbox : null;
  const form = run.form !== undefined ? run.form : same ? prev.form : null;
  // The server leg of a finished local search keeps its hits and asks the
  // server only for what the store does not already have, as the TUI does.
  const keep =
    mode === "server" && same && prev.mode === "local" && prev.status === "done" && prev.mailbox === mailbox
      ? prev.hits
      : [];
  const search: SearchState = {
    query: q,
    account,
    mode,
    hits: keep,
    operationId: null,
    status: "searching",
    seq: s.searchSeq + 1,
    error: null,
    summary: null,
    early: [],
    restore: prev?.restore ?? { selection: s.selection, focus: s.focus },
    mailbox,
    chain: mode === "local" && (run.chain ?? false),
    form,
    order: s.searchOrder,
    // The kept hits keep the order their pass echoed.
    echoed: { local: keep.length > 0 && prev ? prev.echoed.local : null, server: null },
  };
  return { ...s, search, searchSeq: search.seq };
}

/**
 * The local pass ended, with hits or refused: a chained search goes on to
 * the server leg, which keeps the hits and excludes them; a refused pass
 * leaves the server to answer alone, as the TUI's overlay does.
 */
export function afterLocalPass(s: AppState): AppState {
  const search = s.search;
  if (!search || search.mode !== "local" || !search.chain) return s;
  if (search.status !== "done" && search.status !== "failed") return s;
  return startSearch(s, "server", search.query, { mailbox: search.mailbox, form: search.form });
}

/** The words the notice line says when the store cannot answer a query the list header's field ran. */
export const REROUTED_NOTICE = "The store's index cannot answer this query, so the server searches it.";

/**
 * `search_local` refused a query the store's index cannot answer (recipient
 * and message-id terms, an OR group with a date or attachment term, or one
 * mixing a filename with another term): the same query goes to the server,
 * which can, scoped to the query's own `in:` mailbox as the form's run is,
 * and the notice line says why (PERSO-115).
 */
export function localRerouted(s: AppState, seq: number, inMailbox: string | null = null): AppState {
  const search = s.search;
  if (!search || search.seq !== seq || search.mode !== "local" || search.status !== "searching") return s;
  const mailbox = search.mailbox ?? inMailbox;
  return withNotice(startSearch(s, "server", search.query, { mailbox, form: search.form }), REROUTED_NOTICE);
}

// ---------------------------------------------------------------------------
// The Server Search form (`ff`): the TUI overlay's fields, whose results
// land in the list pane as every search's do.
// ---------------------------------------------------------------------------

export const EMPTY_SEARCH_FORM: SearchForm = {
  from: "",
  to: "",
  subject: "",
  keywords: "",
  after: "",
  before: "",
  attachment: false,
  advanced: "",
};

export const SCOPE_LABEL: Record<SearchScope, string> = { mailbox: "Current Mailbox", account: "Current Account" };

/** The TUI's words for a Current Mailbox scope with no server folder to search. */
export const NO_MAILBOX_TARGET = "Current mailbox has no server search target";

/** A non-blank Advanced line takes over: the structured fields are greyed and ignored. */
export function advancedActive(fields: SearchForm): boolean {
  return fields.advanced.trim() !== "";
}

/**
 * Open the form on the account a search would run on. It opens with the
 * shown search's form when it came from one, else blank with the list
 * header's typed text as its keywords; the scope is the account, the TUI's
 * default, unless the shown form searched one mailbox.
 */
export function openServerSearch(s: AppState): AppState {
  const account = s.search?.account ?? s.selection.account;
  if (!account) return withNotice(s, "No account is selected");
  const slug = s.search ? s.search.restore.selection.mailbox : s.selection.mailbox;
  const row = slug ? mailboxRow(s, account, slug) : null;
  const mailbox = row && row.role !== "drafts" ? row.label : null;
  const typed = s.filter.trim();
  const form: SearchFormState = s.search?.form ?? {
    fields: { ...EMPTY_SEARCH_FORM, keywords: typed && !s.search ? typed : "" },
    scope: "account",
  };
  return {
    ...s,
    overlay: "server_search",
    serverSearchDialog: { account, mailbox, form },
    dialog: null,
    composeDialog: null,
    attachDialog: null,
    rsvpDialog: null,
    inviteDialog: null,
    signaturesDialog: null,
  };
}

/** An account's mailbox row by slug: the listing once loaded, else the snapshot's. */
function mailboxRow(s: AppState, account: string, slug: string): { role: string; label: string } | null {
  const rows = s.mailboxes[account]?.data?.mailboxes ?? s.bootstrap?.snapshot.mailboxes[account] ?? [];
  const row = rows.find((m) => m.slug === slug);
  return row ? { role: row.role, label: row.label } : null;
}

/** The form's run, once `search_query` built its query and the scope resolved. */
export type FormRun = { account: string; query: string; local: boolean; mailbox: string | null; form: SearchFormState };

/** Run the form: the overlay closes and the list pane shows the results. */
export function runForm(s: AppState, run: FormRun): AppState {
  const closed: AppState = { ...s, overlay: null, serverSearchDialog: null };
  // The store answers first when its index can, then the server leg runs
  // with the hits excluded; a query only the server can answer goes there
  // at once.
  return startSearch(closed, run.local ? "local" : "server", run.query, {
    account: run.account,
    mailbox: run.mailbox,
    chain: run.local,
    form: run.form,
  });
}

/**
 * Build the form's query with `search_query` and run it, or say why not:
 * the parser's refusal verbatim, the TUI's prompt for a blank form, or its
 * words for a mailbox scope with nothing to search. Null once it runs.
 */
export async function submitServerSearch(
  dispatch: Dispatch<Action>,
  dialog: { account: string; mailbox: string | null },
  form: SearchFormState,
): Promise<string | null> {
  let plan;
  try {
    plan = await cmd.searchQuery(form.fields);
  } catch (e) {
    return asGuiError(e).message;
  }
  if (plan.kind === "blank") return "Fill the form and press Enter to search";
  if (plan.kind === "invalid") return plan.message;
  // The query's own `in:` names the mailbox; else the scope toggle decides.
  let mailbox: string | null = plan.in_mailbox;
  if (mailbox === null && form.scope === "mailbox") {
    if (dialog.mailbox === null) return NO_MAILBOX_TARGET;
    mailbox = dialog.mailbox;
  }
  dispatch({ type: "search_run", run: { account: dialog.account, query: plan.query, local: plan.local, mailbox, form } });
  return null;
}

function addHit(search: SearchState, hit: SearchHit): SearchState {
  // `message_id` is the dedup key, so a hit without one is never a duplicate
  // and is keyed by its position instead.
  if (hit.message_id === null) {
    const keyed = { ...hit, key: `${hit.mailbox}\u0000#${search.hits.length}` };
    return { ...search, hits: placed(search, keyed) };
  }
  if (search.hits.some((h) => h.message_id === hit.message_id && h.mailbox === hit.mailbox)) return search;
  return { ...search, hits: placed(search, hit) };
}

/**
 * The hits with a streamed one in: at its date under newest or oldest first,
 * where the settle's merge will leave it, so the list is never out of order
 * while the hits stream; appended under best match first, and for a daemon
 * that numbers no hit (one that predates PERSO-273 and orders nothing).
 */
function placed(search: SearchState, hit: SearchHit): SearchHit[] {
  const order = hit.seq === null ? null : dateMerge(onServer(search.order), search.echoed.local);
  const at = order === null ? search.hits.length : datePosition(order, search.hits, hit.date_sort, (h) => h.date_sort);
  return [...search.hits.slice(0, at), hit, ...search.hits.slice(at)];
}

function summaryOf(result: unknown): SearchState["summary"] {
  if (typeof result !== "object" || result === null) return null;
  // A daemon that predates PERSO-131 sends neither `coverage` nor `local_terms`.
  const r = result as Partial<Record<keyof ServerSearchSettled, unknown>>;
  const localTerms =
    r.coverage === "local" && Array.isArray(r.local_terms)
      ? r.local_terms.filter((t): t is string => typeof t === "string")
      : [];
  // Why the store searched a mailbox the server could not (PERSO-214), each
  // reason once, after the terms: the note `mp mail search` prints. A daemon that
  // predates the field sends none.
  const localReasons: string[] = [];
  if (r.coverage === "local" && Array.isArray(r.local_mailboxes)) {
    for (const local of r.local_mailboxes) {
      const reason = typeof local === "object" && local !== null ? (local as { reason?: unknown }).reason : null;
      if (typeof reason === "string" && reason !== "" && !localReasons.includes(reason)) localReasons.push(reason);
    }
  }
  return {
    hits: typeof r.hits === "number" ? r.hits : 0,
    unreachable: Array.isArray(r.unreachable) ? r.unreachable.length : 0,
    localTerms,
    localReasons,
    // A daemon that predates PERSO-175 sends neither: an answer it never cut.
    truncated: r.truncated === true,
    capped: r.capped === true,
  };
}

function applySignal(search: SearchState, sig: SearchSignal): SearchState {
  if (sig.operation_id !== search.operationId) return search;
  // Nothing about an operation follows its end.
  if (search.status !== "running") return search;
  switch (sig.kind) {
    case "hit":
      return addHit(search, sig.hit);
    case "finish":
      switch (sig.state) {
        case "succeeded": {
          // The hits streamed mailbox by mailbox; the settle's `hit_order`,
          // merged by date with the local pass's under newest and oldest
          // first, is the one list every client shows (PERSO-273).
          const r = (typeof sig.result === "object" && sig.result !== null ? sig.result : {}) as Partial<
            Record<keyof ServerSearchSettled, unknown>
          >;
          const hits = arrange(search, { order: echoedOrder(r.order), hitOrder: r.hit_order });
          const server = hits.some((h) => h.origin === "server") ? echoedOrder(r.order) : null;
          return {
            ...search,
            hits,
            status: "done",
            summary: summaryOf(sig.result),
            echoed: { ...search.echoed, server },
          };
        }
        case "cancelled":
          return { ...search, status: "cancelled" };
        case "failed":
          return { ...search, status: "failed", error: sig.error ?? "the server search failed" };
        default:
          return search;
      }
    case "dropped":
      return { ...search, status: "dropped", error: sig.reason };
  }
}

/** Route one signal: to the running search, or held until its id is known. */
export function signal(s: AppState, sig: SearchSignal): AppState {
  const search = s.search;
  if (!search || search.mode !== "server") return s;
  if (search.operationId === null) {
    if (search.status !== "searching") return s;
    return { ...s, search: { ...search, early: [...search.early, sig] } };
  }
  const next = applySignal(search, sig);
  return next === search ? s : { ...s, search: next };
}

export function serverHitSignal(payload: unknown): SearchSignal {
  const p = payload as ServerHitPayload;
  return { kind: "hit", operation_id: p.operation_id, hit: serverHit(p.hit, typeof p.seq === "number" ? p.seq : null) };
}

export function finishedSignal(payload: unknown): SearchSignal {
  const p = payload as OperationFinishedPayload;
  return {
    kind: "finish",
    operation_id: p.operation_id,
    state: p.state,
    result: p.result ?? null,
    error: p.error?.message ?? null,
  };
}

export function settledSignal(operation_id: string, status: OperationStatus): SearchSignal {
  return {
    kind: "finish",
    operation_id,
    state: status.state,
    result: status.result,
    error: status.error?.message ?? null,
  };
}

/** `search_server_start` answered: adopt the id and replay what came early. */
export function serverStarted(s: AppState, seq: number, operationId: string): AppState {
  const search = s.search;
  if (!search || search.seq !== seq || search.mode !== "server" || search.status !== "searching") return s;
  let next: SearchState = { ...search, operationId, status: "running", early: [] };
  for (const sig of search.early) next = applySignal(next, sig);
  return { ...s, search: next };
}

/**
 * `message_fetch` of the server-only hit `key` answered: the hit is the row
 * it landed in, as the TUI's overlay resolves the hit, and the reader opens
 * it when the cursor is still on it. The row reaches its mailbox's list
 * through the counts invalidation the daemon publishes.
 */
export function hitFetched(s: AppState, key: string, outcome: FetchOutcome): AppState {
  const text = outcome.already_present ? "Already in the local store" : "Fetched into the local store";
  const next = pushNotice(s, { kind: "applied", account: outcome.account, text });
  const search = next.search;
  const hit = search?.hits.find((h) => h.key === key);
  if (!search || !hit || search.account !== outcome.account) return next;
  const fetched = { ...hit, row_id: outcome.row_id, selector: outcome.selector };
  const hits = search.hits.map((h) => (h === hit ? fetched : h));
  const withHits: AppState = { ...next, search: { ...search, hits } };
  if (next.selection.hit !== key || hit.message_id === null) return withHits;
  const message = { row_id: outcome.row_id, message_id: hit.message_id, selector: outcome.selector, verified: true };
  return { ...withHits, selection: { ...withHits.selection, hit: null, draft: null, message } };
}
