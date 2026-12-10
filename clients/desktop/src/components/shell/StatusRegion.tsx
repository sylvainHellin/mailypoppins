import { useCallback } from "react";
import { CircleAlert, CloudOff, KeyRound, LogIn, RefreshCw, Power, SquarePen, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { bannerFor, type AppState } from "@/app/state";
import { checkAccount, checkLabel, loginRejected, sharedPassword, shownChecks } from "@/app/health";
import { openConfig } from "@/app/interop";
import type { HealthCheck, RejectedLogin } from "@/protocol/types";
import { queueDepth, queueText } from "@/app/outbox";
import { shallowEqual, useAppSelector, useDispatch, useGetState } from "@/app/store";
import { signInOrShow } from "@/app/signin";
import { LIFETIME_MS } from "@/app/activity";
import { useWindDown } from "@/hooks/use-wind-down";

/**
 * The notice line: it leaves after LIFETIME_MS's line, held while the pointer
 * rests on it, and a new text starts the time again. Its own component, so
 * its timer and hover end with it.
 */
function NoticeLine({ text }: { text: string }) {
  const dispatch = useDispatch();
  const done = useCallback(() => dispatch({ type: "notice", text: null }), [dispatch]);
  const hover = useWindDown(LIFETIME_MS.line, done, text);
  return (
    <div
      data-slot="notice-line"
      {...hover}
      className="fixed bottom-4 left-1/2 z-40 -translate-x-1/2 rounded-lg border border-border bg-popover px-3 py-1.5 text-sm text-popover-foreground shadow-md"
    >
      {text}
    </div>
  );
}

/**
 * One health check that is not ok, a line under the connection banner: the
 * icon carries the level, the text stays calm, and `config_loaded` offers the
 * file, which is where a warning about it is fixed. An account whose login
 * the server rejected (`rejected`, PERSO-296) offers the dialog that sets
 * the IMAP or the SMTP password, or for a Graph account the sign-in, the
 * in-app way to the command its detail names. Dismissing hides
 * it until the check's detail changes: a blocked account is a normal state
 * of a machine running a second engine, and a line that cannot go is a nag.
 */
function HealthLine({ check, rejected }: { check: HealthCheck; rejected: RejectedAccount | null }) {
  const dispatch = useDispatch();
  const getState = useGetState();
  const shared = useAppSelector((s) => (rejected ? sharedPassword(s, rejected.account) : false));
  return (
    <div
      data-health={check.name}
      data-status={check.status}
      className="flex items-center gap-2 border-b border-border bg-card px-4 py-1.5 text-sm"
    >
      <CircleAlert aria-hidden="true" className={`size-4 shrink-0 ${check.status === "fail" ? "text-destructive" : "text-warning"}`} />
      <span className="min-w-0 flex-1 break-words">
        {checkLabel(check.name)}: {check.detail}
      </span>
      {check.name === "config_loaded" ? (
        <Button size="xs" variant="outline" onClick={() => void openConfig(dispatch)}>
          <SquarePen aria-hidden="true" />
          Open config.toml
        </Button>
      ) : null}
      {rejected?.kind === "graph" ? (
        <Button
          size="xs"
          variant="outline"
          aria-label={`Sign ${rejected.account} in again`}
          onClick={() => signInOrShow(getState(), dispatch, rejected.account)}
        >
          <LogIn aria-hidden="true" />
          Sign in again
        </Button>
      ) : rejected && rejected.kind !== "ews" && rejected.kind !== "caldav" ? (
        <PasswordButton account={rejected.account} kind={shared ? null : rejected.kind} />
      ) : null /* An EWS or CalDAV calendar's login (PERSO-256, PERSO-257) is the calendar check's; its detail names the command. */}
      <Button
        size="icon-xs"
        variant="ghost"
        aria-label={`Dismiss ${checkLabel(check.name)}`}
        onClick={() => dispatch({ type: "dismiss_check", name: check.name, status: check.status, detail: check.detail })}
      >
        <X aria-hidden="true" />
      </Button>
    </div>
  );
}

/**
 * The button that opens the dialog setting the `kind` password `account`'s
 * rejected login needs, or with `null` the one password both logins use
 * (PERSO-297), the command the daemon's sentence names.
 */
function PasswordButton({ account, kind }: { account: string; kind: "imap" | "smtp" | null }) {
  const dispatch = useDispatch();
  const label = kind === null ? "Set password" : `Set ${kind.toUpperCase()} password`;
  return (
    <Button
      size="xs"
      variant="outline"
      aria-label={`${label} for ${account}`}
      onClick={() => dispatch({ type: "open_password", account, kind })}
    >
      <KeyRound aria-hidden="true" />
      {label}
    </Button>
  );
}

/** An account whose login the server rejected, and which login. */
type RejectedAccount = { account: string; kind: RejectedLogin };

/** The account of an `account:<name>` check whose login the server rejected, with that login, or null. */
function rejectedAccount(state: AppState, check: HealthCheck): RejectedAccount | null {
  const account = checkAccount(check.name);
  const kind = account !== null ? loginRejected(state, account) : null;
  return account !== null && kind !== null ? { account, kind } : null;
}

type Line = { check: HealthCheck; rejected: ReturnType<typeof rejectedAccount> };

/** The health checks shown, each with the account whose login it rejected. */
function healthLines(s: AppState): Line[] {
  return shownChecks(s).map((check) => ({ check, rejected: rejectedAccount(s, check) }));
}

function sameLines(a: Line[], b: Line[]): boolean {
  return a.length === b.length && a.every((l, i) => l.check === b[i].check && shallowEqual(l.rejected, b[i].rejected));
}

/**
 * The connection banners, the daemon's health checks that are not ok, the
 * transient notices and the queue depth (SYN-06), in one polite live region
 * that is always mounted, so a screen reader hears each change.
 */
export function StatusRegion() {
  const banner = useAppSelector(bannerFor);
  const notice = useAppSelector((s) => s.notice);
  const queue = useAppSelector((s) => queueText(queueDepth(s)));
  const lines = useAppSelector(healthLines, sameLines);

  return (
    <div aria-live="polite" role="status" className="contents">
      {banner?.kind === "reconnecting" ? (
        <div data-banner="reconnecting" className="flex items-center gap-2 border-b border-border bg-card px-4 py-1.5 text-sm text-warning">
          <CloudOff aria-hidden="true" className="size-4" />
          <span>Reconnecting to the daemon: {banner.reason}. What you see may be out of date.</span>
        </div>
      ) : banner?.kind === "resync" ? (
        <div data-banner="resync" className="flex items-center gap-2 border-b border-border bg-card px-4 py-1.5 text-sm text-link">
          <RefreshCw aria-hidden="true" className="size-4 animate-spin" />
          <span>Resynchronising with the daemon ({banner.reason})…</span>
        </div>
      ) : banner?.kind === "shutting_down" ? (
        <div data-banner="shutting_down" className="flex items-center gap-2 border-b border-border bg-card px-4 py-1.5 text-sm text-warning">
          <Power aria-hidden="true" className="size-4" />
          <span>The daemon is shutting down.</span>
        </div>
      ) : null}
      {lines.map(({ check, rejected }) => (
        <HealthLine key={check.name} check={check} rejected={rejected} />
      ))}
      {notice ? <NoticeLine text={notice} /> : null}
      {/* Mounted at 0, visually hidden and empty, so the first depth is announced. */}
      <div
        data-slot="queue-depth"
        className={queue ? "pointer-events-none fixed bottom-4 left-4 z-30 rounded-md border border-border bg-card px-2 py-1 text-xs text-muted-foreground tabular-nums shadow-sm" : "sr-only"}
      >
        {queue}
      </div>
    </div>
  );
}
