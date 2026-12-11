import { TriangleAlert, LoaderCircle, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { SearchState } from "@/app/state";

function describe(search: SearchState): string {
  const n = search.hits.length;
  const results = `${n} ${n === 1 ? "result" : "results"}`;
  const where = `${search.mode === "server" ? "on the server" : "in the store"}${search.mailbox ? ` in ${search.mailbox}` : ""}`;
  switch (search.status) {
    case "searching":
      if (search.mode === "server") return `Starting the server search… ${results} so far`;
      return search.chain ? "Searching the store, then the server…" : "Searching the store…";
    case "running":
      return `Searching the server… ${results} so far`;
    case "done": {
      const unreachable = search.summary?.unreachable ?? 0;
      // The CLI's caveat (PERSO-122): un-synced mail is not covered by a term the store answered,
      // nor in a mailbox the store searched because the server could not (PERSO-214).
      const answered = [...(search.summary?.localTerms ?? []), ...(search.summary?.localReasons ?? [])];
      const local = answered.length ? ` (local store only: ${answered.join(", ")})` : "";
      const line = `${results} ${where}${local}${unreachable ? `, ${unreachable} mailbox${unreachable === 1 ? "" : "es"} unreachable` : ""}`;
      return `${line}${cutNote(search)}`;
    }
    case "cancelled":
      return `Server search cancelled, ${results}`;
    case "failed":
      return `The search failed: ${search.error ?? "unknown error"}`;
    case "dropped":
      return `The server search was dropped: ${search.error ?? "the daemon restarted"}`;
  }
}

/**
 * The sentence after a server search the limit or Microsoft Graph's cap cut
 * (PERSO-175), in the words of `mp mail search` and the TUI footer, with a
 * narrower search as the remedy, since the search bar takes no limit.
 */
function cutNote(search: SearchState): string {
  if (search.summary?.capped) {
    return ". Microsoft Graph stops a search at 1000 results: narrow the query (after:, before:, in:) to reach the rest.";
  }
  if (search.summary?.truncated) {
    return `. More results than the ${search.hits.length} shown: narrow the search to see the rest.`;
  }
  return "";
}

/** A failure in the parser's lines (a message with a caret line under the query), or null. */
function parseError(search: SearchState): string | null {
  return search.status === "failed" && search.error?.includes("\n") ? search.error : null;
}

/** The search's progress, its outcome, and the cancel while the server runs. */
export function SearchStatusBar({
  search,
  onCancel,
  onServer,
  onExit,
}: {
  search: SearchState;
  onCancel: () => void;
  onServer: () => void;
  onExit: () => void;
}) {
  const busy = search.status === "searching" || search.status === "running";
  const bad = search.status === "failed" || search.status === "dropped";
  return (
    <div
      data-slot="search-status"
      data-status={search.status}
      className="flex min-h-7 items-center gap-2 text-xs"
    >
      {busy ? <LoaderCircle aria-hidden="true" className="size-3.5 shrink-0 animate-spin text-link" /> : null}
      {bad ? <TriangleAlert aria-hidden="true" className="size-3.5 shrink-0 text-destructive" /> : null}
      {/* A failure and a settled search wrap, so the daemon's whole sentence reads (PERSO-115) and so does
          why the store answered for the server (PERSO-214); progress stays one line. */}
      <span
        role={bad ? "alert" : "status"}
        title={describe(search)}
        className={`min-w-0 flex-1 ${busy ? "truncate" : "break-words whitespace-normal"} ${bad ? "text-destructive" : "text-muted-foreground"}`}
      >
        {parseError(search) !== null ? (
          <>
            The search failed:
            {/* The parser's three lines, as the TUI and the Server Search dialog show them: the caret under the query. */}
            <span data-slot="search-parse-error" className="block font-mono whitespace-pre-wrap">
              {parseError(search)}
            </span>
          </>
        ) : (
          describe(search)
        )}
      </span>
      {search.mode === "server" && busy ? (
        <Button size="xs" variant="outline" disabled={search.status !== "running"} onClick={onCancel}>
          Cancel
        </Button>
      ) : null}
      {search.mode === "local" && search.status === "done" ? (
        <Button size="xs" variant="outline" onClick={onServer}>
          Search server
        </Button>
      ) : null}
      <Button size="icon-xs" variant="ghost" aria-label="Close the search (Escape)" onClick={onExit}>
        <X aria-hidden="true" />
      </Button>
    </div>
  );
}
