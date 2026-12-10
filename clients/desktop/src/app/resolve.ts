// A drafts-mirror conflict settled by hand (PERSO-395): `cL` keeps the local
// text and `cS` the server's, on the Drafts row in conflict, the conflict
// copy or the draft beside it, each after the TUI's confirmation naming the
// text that goes; the conflict row's two buttons open the same one. The
// daemon's `draft.resolve` does the work, and its watcher's events move the
// rows.

import type { Dispatch } from "react";
import type { Action } from "@/app/reducer";
import { draftsShown, filteredDrafts, type AppState, type MutationDialog } from "@/app/state";
import * as cmd from "@/lib/commands";
import { asGuiError } from "@/lib/gui-types";

export type ResolveKeep = "local" | "server";

type ResolveDialog = Extract<MutationDialog, { kind: "resolve" }>;

function notice(dispatch: Dispatch<Action>, text: string): void {
  dispatch({ type: "notice", text });
}

/** The TUI's confirmation, or why there is none: a row that is not in conflict. */
export function resolveDialog(s: AppState, account: string, id: string, keep: ResolveKeep): ResolveDialog | string | null {
  const row = filteredDrafts(s.messages.data, "").find((d) => d.id === id);
  if (!row) return null;
  if (row.server?.state !== "conflict") return `${row.selector} is not in conflict`;
  const subject = row.subject ?? "";
  return keep === "local"
    ? {
        kind: "resolve",
        account,
        id,
        keep,
        title: "Keep the local text?",
        detail: `The server's text of '${subject}' goes to drafts/.retired/ and the local text replaces it on the server`,
      }
    : {
        kind: "resolve",
        account,
        id,
        keep,
        title: "Keep the server's text?",
        detail: `The local text of '${subject}' (the conflict copy) goes to drafts/.retired/`,
      };
}

/** Open the confirmation for the draft `id` of the shown Drafts list, or say why not. */
export function resolveRow(s: AppState, dispatch: Dispatch<Action>, id: string, keep: ResolveKeep): void {
  const account = s.selection.account;
  if (!account) return;
  const dialog = resolveDialog(s, account, id, keep);
  if (typeof dialog === "string") return notice(dispatch, dialog);
  if (dialog) dispatch({ type: "open_dialog", dialog });
}

/** `cL`, `cS`, Drafts only: the draft under the cursor. */
export function resolveCursor(s: AppState, dispatch: Dispatch<Action>, keep: ResolveKeep): void {
  if (!draftsShown(s) || !s.selection.account) {
    notice(dispatch, `Resolve conflict (c ${keep === "local" ? "L" : "S"}) is only available in Drafts`);
    return;
  }
  if (s.selection.draft) resolveRow(s, dispatch, s.selection.draft, keep);
}

/** The confirmation's OK: the daemon settles the conflict, and the activity area says what went. */
export async function runResolve(dialog: ResolveDialog, dispatch: Dispatch<Action>): Promise<void> {
  dispatch({ type: "overlay", overlay: null });
  const { account } = dialog;
  try {
    const r = await cmd.draftResolve(account, dialog.id, dialog.keep);
    dispatch({
      type: "activity",
      kind: "applied",
      account,
      text: `Kept the ${r.kept} text in ${r.selector}; ${r.dropped ?? "nothing"} went to drafts/.retired/`,
    });
  } catch (e: unknown) {
    dispatch({ type: "activity", kind: "failed", account, text: `Resolve failed: ${asGuiError(e).message}` });
  }
}
