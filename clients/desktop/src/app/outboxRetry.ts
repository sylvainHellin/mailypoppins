// The words of a send the outbox retries on its own (PERSO-330): a send
// whose recipients the transport never reached (the lookup, the connect or
// the TLS handshake failed) is sent again by the daemon's drains for a day
// after it was queued, then parked as failed. Mirrors `mp_client::format`'s
// `retry_until_phrase`, `next_try_phrase` and `retry_stopped_sentence`, so
// the CLI, the TUI and the desktop say it alike from the same daemon data.
// Apart from app/outbox.ts because app/pending.ts words a send's result
// with them, and app/outbox.ts already imports app/pending.ts.

import type { OutboxRow } from "@/protocol/types";

/**
 * How long the outbox retries such a send, from when it was queued:
 * `mp_protocol::send::UNREACHED_RETRY_HOURS`, which ts-rs does not export,
 * pinned to it by a test that reads the Rust source.
 */
export const UNREACHED_RETRY_HOURS = 24;

/** A unix timestamp in local time to the minute, as `mp outbox list` prints it. */
export function localMinute(ts: number): string {
  if (ts <= 0) return "-";
  const d = new Date(ts * 1000);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** Whether the daemon retries this queued row on its own: its last pass never reached the server. */
export function retrying(row: OutboxRow): row is OutboxRow & { retry_at: number; retry_until: number } {
  return row.retry_at != null && row.retry_until != null;
}

/** Until when the outbox retries it: the local minute, and that it is a day after it was queued. */
export function retryUntilPhrase(retryUntil: number): string {
  return `until ${localMinute(retryUntil)}, ${UNREACHED_RETRY_HOURS} hours after it was queued`;
}

/** When the outbox next tries it: the minute its backoff ends, or the next sync once it has. */
export function nextTryPhrase(retryAt: number, now: number): string {
  return retryAt > now ? `next try after ${localMinute(retryAt)}` : "next try with the next sync";
}

/** What a row the drains parked once they stopped retrying it says, before the way to send it. */
export function retryStoppedSentence(): string {
  return `stopped retrying ${UNREACHED_RETRY_HOURS} hours after it was queued, the server still out of reach, so nothing was sent`;
}
