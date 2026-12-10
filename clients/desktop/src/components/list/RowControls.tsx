// The pointer affordances inside a list row: the mark box, and the unread
// and flag toggles. Each is out of the tab order (the list keeps one roving
// tab stop) and has its key: `v`, `u`, `*`.

import { memo, type MouseEvent, type ReactNode } from "react";
import { Bot, Check, CircleCheck, LoaderCircle, Star, StickyNote } from "lucide-react";
import { NOTE_LABEL } from "@/app/notes";
import type { NoteState } from "@/protocol/types";

/** A click inside a row that must not select or open the row. */
function own(handler: (e: MouseEvent) => void) {
  return (e: MouseEvent) => {
    e.stopPropagation();
    handler(e);
  };
}

const stop = (e: MouseEvent) => e.stopPropagation();

function RowButton({
  label,
  pressed,
  onClick,
  className,
  children,
  role,
}: {
  label: string;
  pressed: boolean;
  onClick: (e: MouseEvent) => void;
  className: string;
  children: ReactNode;
  role?: "checkbox";
}) {
  return (
    <button
      type="button"
      tabIndex={-1}
      role={role}
      aria-label={label}
      aria-pressed={role ? undefined : pressed}
      aria-checked={role ? pressed : undefined}
      title={label}
      onClick={own(onClick)}
      onDoubleClick={stop}
      className={`inline-flex shrink-0 cursor-pointer items-center justify-center rounded-sm outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-ring ${className}`}
    >
      {children}
    </button>
  );
}

// The controls are memoised and take the row's own handler with the value it
// is called on (`target`) rather than a closure made in the row's render: a
// cursor move renders the two rows it touches, and their controls, whose
// props are then the same, render nothing (the desktop perf campaign, F3b).

type MarkBoxProps<T> = {
  marked: boolean;
  /** Any row of the list is marked: every box shows, not only on hover. */
  anyMarked: boolean;
  /** What `onToggle` is called on: the row, its id or its conversation. */
  target: T;
  onToggle: (target: T, range: boolean) => void;
};

/** The multi-select box: a click toggles the row's mark, Shift+click marks the range. */
export const MarkBox = memo(function MarkBox<T>({ marked, anyMarked, target, onToggle }: MarkBoxProps<T>) {
  return (
    <RowButton
      role="checkbox"
      label="Mark"
      pressed={marked}
      onClick={(e) => onToggle(target, e.shiftKey)}
      className={`size-4 border ${
        marked ? "border-link bg-link text-background" : "border-input text-transparent"
      } ${marked || anyMarked ? "" : "opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100"}`}
    >
      <Check aria-hidden="true" className="size-3" />
    </RowButton>
  );
}) as <T>(props: MarkBoxProps<T>) => ReactNode;

type ToggleProps<T> = { target: T; onToggle: (target: T) => void };

/** The unread dot as a toggle: pressed while the row is unread. */
export const UnreadToggle = memo(function UnreadToggle<T>({ unread, target, onToggle }: { unread: boolean } & ToggleProps<T>) {
  return (
    <RowButton
      label="Unread"
      pressed={unread}
      onClick={() => onToggle(target)}
      className={`size-4 ${unread ? "" : "opacity-0 group-hover:opacity-100"}`}
    >
      <span aria-hidden="true" className={`size-2 rounded-full ${unread ? "bg-link" : "border border-input"}`} />
    </RowButton>
  );
}) as <T>(props: { unread: boolean } & ToggleProps<T>) => ReactNode;

/** The star as a toggle: pressed while the row is flagged. */
export const FlagToggle = memo(function FlagToggle<T>({ flagged, target, onToggle }: { flagged: boolean } & ToggleProps<T>) {
  return (
    <RowButton
      label="Flagged"
      pressed={flagged}
      onClick={() => onToggle(target)}
      className={`size-5 ${flagged ? "text-warning" : "text-muted-foreground opacity-0 group-hover:opacity-100"}`}
    >
      <Star aria-hidden="true" className={`size-3.5 ${flagged ? "fill-current" : ""}`} />
    </RowButton>
  );
}) as <T>(props: { flagged: boolean } & ToggleProps<T>) => ReactNode;

/**
 * The note on the row beside its star (PERSO-315): open, handed off to the
 * agent, or done; nothing when the row has none. `n` sets or edits it.
 */
export const NoteGlyph = memo(function NoteGlyph({ state }: { state: NoteState | undefined }) {
  if (!state) return null;
  const Icon = state === "open" ? StickyNote : state === "handed_off" ? Bot : CircleCheck;
  const tone = state === "open" ? "text-link" : "text-muted-foreground";
  return <Icon role="img" aria-label={NOTE_LABEL[state]} data-note={state} className={`size-3.5 shrink-0 ${tone}`} />;
});

/** A change the daemon has not confirmed yet. */
export function PendingMark() {
  return <LoaderCircle aria-hidden="true" data-slot="pending" className="size-3.5 animate-spin text-muted-foreground" />;
}
