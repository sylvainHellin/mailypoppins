import { Tooltip as TooltipPrimitive } from "@base-ui/react/tooltip"

// Its own module, apart from tooltip.tsx: the app wraps its first paint in
// the provider, while the tooltips themselves load on demand (tooltip-layer.ts).
function TooltipProvider({
  delay = 0,
  ...props
}: TooltipPrimitive.Provider.Props) {
  return (
    <TooltipPrimitive.Provider
      data-slot="tooltip-provider"
      delay={delay}
      {...props}
    />
  )
}

export { TooltipProvider }
