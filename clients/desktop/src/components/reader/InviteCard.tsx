import { memo, useId } from "react";
import { Check, CircleHelp, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { EventCard } from "@/components/calendar/EventCard";
import { cardEventId, isSentMailbox, RESPONSE_LABEL, rsvpOf, rsvpRefusal, sendRsvp } from "@/app/rsvp";
import { useAppSelector, useDispatch } from "@/app/store";
import { readerKey, RSVP_RESPONSES, type AppState, type RsvpResponse } from "@/app/state";
import type { MessageMeta } from "@/lib/gui-types";

const ICON: Record<RsvpResponse, typeof Check> = { accept: Check, tentative: CircleHelp, decline: X };

/**
 * The invitation an email carries, under the reader's header
 * (clients/desktop/docs/reader.md, "Invitations"): the shared event card and
 * the three replies, through `event.respond` (PERSO-200). On an account with
 * a calendar backend the card names its server event, which the replies
 * answer, so the server calendar and the organizer both hear of it; else the
 * reply is a mail to the organizer. A reply the TUI would refuse is
 * disabled, with the TUI's sentence below the buttons; any other refusal is
 * the daemon's, in the notice line. `t v` opens the choice with a comment.
 * It reads only its card, the mailbox's role and its own reply in flight, so
 * a toast or a progress tick elsewhere renders nothing here.
 */
export const InviteCard = memo(function InviteCard({ meta }: { meta: MessageMeta }) {
  const dispatch = useDispatch();
  const reasonId = useId();
  const { l, organizer, running } = useAppSelector((s) => inviteSlice(s, meta));
  if (!l || (l.loadedGen === 0 && !l.error)) {
    return (
      <div aria-busy="true" aria-label="Loading the invitation" className="flex flex-col gap-2 border-b border-border px-5 py-4">
        <Skeleton className="h-5 w-1/2" />
        <Skeleton className="h-4 w-1/3" />
      </div>
    );
  }
  if (l.data === null) {
    return (
      <p role={l.error ? "alert" : undefined} data-slot="invite-card-empty" className="border-b border-border px-5 py-3 text-sm text-muted-foreground">
        {l.error ? `The invitation did not load: ${l.error.message}` : "This email carries no invitation the store could read."}
      </p>
    );
  }
  const card = l.data;
  const event = card.event;
  const server = card.event_id !== null;
  const refusal = rsvpRefusal(event, organizer);
  const target = { account: meta.account, event: cardEventId(card, meta.row_id), summary: event.summary?.trim() || meta.subject || "(no subject)" };
  return (
    <div data-slot="invite-card" className="border-b border-border px-5 py-4">
      <EventCard event={event} organizer={organizer} label="Invitation">
        <div role="group" aria-label="Reply to the invitation" className="flex flex-wrap items-center gap-1.5 pt-1">
          {RSVP_RESPONSES.map((response) => {
            const Icon = ICON[response];
            return (
              <Button
                key={response}
                size="sm"
                variant="outline"
                disabled={refusal !== null || running !== null}
                aria-describedby={refusal ? reasonId : undefined}
                data-response={response}
                onClick={() => void sendRsvp(dispatch, target, response)}
              >
                <Icon aria-hidden="true" />
                {RESPONSE_LABEL[response]}
              </Button>
            );
          })}
        </div>
        {refusal ? (
          <p id={reasonId} data-slot="rsvp-refusal" className="text-xs text-muted-foreground">
            {refusal}
          </p>
        ) : running ? (
          <p data-slot="rsvp-sending" className="text-xs text-muted-foreground" aria-live="polite">
            Sending {RESPONSE_LABEL[running.response]}…
          </p>
        ) : (
          <p data-slot="rsvp-route" className="text-xs text-muted-foreground">
            {server
              ? "The answer goes to the server calendar, which tells the organizer; t v adds a comment or keeps it from the organizer."
              : "The answer is a reply mail to the organizer; t v adds a comment."}
          </p>
        )}
      </EventCard>
    </div>
  );
});

/** The card the reader shows for `meta`, whether its mailbox is a sent one, and the reply to it still running. */
function inviteSlice(s: AppState, meta: MessageMeta) {
  const l = s.invites[readerKey(meta.account, meta.row_id)];
  const card = l?.data;
  return {
    l,
    organizer: isSentMailbox(s, meta.account, meta.mailbox),
    running: card ? rsvpOf(s, meta.account, cardEventId(card, meta.row_id)) : null,
  };
}
