import type { AttachmentItem } from "@/app/state";

/** The tag an inline image of the body carries after the real attachments (PERSO-165). */
export function InlineTag({ item }: { item: AttachmentItem }) {
  return item.inline ? (
    <span data-slot="inline-tag" className="shrink-0 text-xs text-muted-foreground group-data-selected/button:text-selection-foreground">
      inline
    </span>
  ) : null;
}
