import { lazyModule } from "@/components/shell/lazy";

/**
 * The tooltips (tooltip.tsx and the popup and positioning code under it),
 * which the first paint does not show: they load on a trigger's first hover
 * or focus, or with the idle preload (components/shell/lazy.tsx).
 */
export const tooltipLayer = lazyModule(() => import("@/components/ui/tooltip"));
