import { createContext } from "react";

/**
 * What a dialog (components/ui/dialog.tsx) tells the lazy wrapper around it
 * (components/shell/lazy.tsx), which keeps a closed dialog mounted only
 * until its close has finished: `mounted` when the dialog mounts, returning
 * its unmount, and `settled` when its open or close has finished animating.
 */
export type DialogSettled = {
  mounted: () => () => void;
  settled: (open: boolean) => void;
};

export const DialogSettledContext = createContext<DialogSettled | null>(null);
