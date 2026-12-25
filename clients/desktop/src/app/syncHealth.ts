// An account's sync health as the daemon last told it: the bootstrap's
// `sync_health`, moved by every `sync.completed`. Held in the bootstrap's
// snapshot, where a fresh bootstrap puts the daemon's own copy, so the two
// never disagree.
import type { AppState } from "@/app/state";
import type { SyncHealth } from "@/protocol/types";

/** The state with `change` laid over the account's sync health. */
export function withSyncHealth(s: AppState, account: string, change: Partial<SyncHealth>): AppState {
  if (!s.bootstrap) return s;
  return {
    ...s,
    bootstrap: {
      ...s.bootstrap,
      snapshot: {
        ...s.bootstrap.snapshot,
        accounts: s.bootstrap.snapshot.accounts.map((a) =>
          a.name === account ? { ...a, sync_health: { ...a.sync_health, ...change } } : a,
        ),
      },
    },
  };
}

/** Why the account's last sync failed, or null when it worked or none has run. */
export function syncFailureOf(s: AppState, account: string): string | null {
  const health = s.bootstrap?.snapshot.accounts.find((a) => a.name === account)?.sync_health;
  return health?.state === "failed" ? (health.reason ?? null) : null;
}
