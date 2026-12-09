import { Skeleton } from "@/components/ui/skeleton";

/**
 * A full-pane view whose chunk has not loaded yet (components/shell/lazy.tsx):
 * the pane's loading state, as a view draws its own while its data loads.
 */
export function ViewLoading({ label }: { label: string }) {
  return (
    <div aria-busy="true" aria-label={`Loading the ${label}`} className="flex h-full min-h-0 flex-col gap-2 p-3">
      {[0, 1, 2].map((i) => (
        <Skeleton key={i} className="h-12 w-full" />
      ))}
    </div>
  );
}
