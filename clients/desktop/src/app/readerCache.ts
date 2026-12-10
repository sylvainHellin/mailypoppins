// The headers of the messages the reader showed or read ahead a moment ago,
// so a move back onto one of them, or onto the neighbour read while the app
// was idle, shows it in the same commit as the move, without a request.
//
// A handful of entries, by `readerKey`, the most recent last. Whatever may
// have changed a message drops it: any `state.invalidate`, `state.remove`,
// `mutations.rolled_back` or `sync.completed` of its account, its own
// `message.body_fetched`, and a bootstrap or `config.changed` drop all of
// them. A flag the user sets is written into the entry, as into the reader.
// `gen` moves with every drop, and an answer asked before it is not kept.

import type { MessageMeta } from "@/lib/gui-types";

export const READER_CACHE_SIZE = 16;

export type ReaderCache = {
  gen: number;
  /** The cached keys, least recently used first. */
  keys: string[];
  metas: Record<string, MessageMeta>;
};

export function emptyReaderCache(gen = 1): ReaderCache {
  return { gen, keys: [], metas: {} };
}

export function cachedMeta(c: ReaderCache, key: string): MessageMeta | null {
  return c.metas[key] ?? null;
}

/** Keep `meta` as the most recent entry, when it was asked at the cache's generation. */
export function cacheMeta(c: ReaderCache, key: string, gen: number, meta: MessageMeta): ReaderCache {
  if (gen !== c.gen) return c;
  if (c.metas[key] === meta && c.keys[c.keys.length - 1] === key) return c;
  const keys = [...c.keys.filter((k) => k !== key), key];
  const metas = { ...c.metas, [key]: meta };
  while (keys.length > READER_CACHE_SIZE) delete metas[keys.shift()!];
  return { gen, keys, metas };
}

/** Mark `key` the most recently shown, so it is the last to go. */
export function touchMeta(c: ReaderCache, key: string): ReaderCache {
  if (!(key in c.metas) || c.keys[c.keys.length - 1] === key) return c;
  return { ...c, keys: [...c.keys.filter((k) => k !== key), key] };
}

/** Drop the entries `drop` names, and every answer still on its way. */
function dropWhere(c: ReaderCache, drop: (key: string) => boolean): ReaderCache {
  const keys = c.keys.filter((k) => !drop(k));
  const metas: Record<string, MessageMeta> = {};
  for (const k of keys) metas[k] = c.metas[k];
  return { gen: c.gen + 1, keys, metas };
}

export function dropAccountMetas(c: ReaderCache, account: string): ReaderCache {
  return dropWhere(c, (k) => k.startsWith(`${account}#`));
}

export function dropMeta(c: ReaderCache, key: string): ReaderCache {
  return dropWhere(c, (k) => k === key);
}

export function clearMetas(c: ReaderCache): ReaderCache {
  return emptyReaderCache(c.gen + 1);
}

/** Apply `patch` to the entry of `key`, when there is one. */
export function patchMeta(c: ReaderCache, key: string, patch: (meta: MessageMeta) => MessageMeta): ReaderCache {
  const meta = c.metas[key];
  return meta ? { ...c, metas: { ...c.metas, [key]: patch(meta) } } : c;
}
