import { Orb } from "@/components/Orb";
import { cn } from "@/lib/utils";
import type { OrbVisualState } from "@vesta/core";

interface AgentIslandCollapsedProps {
  name: string;
  orbState: OrbVisualState;
  statusLabel: string;
  error: string;
  /** Keep clear of the navbar buttons on a phone, where a guest's longer status would cover them. */
  compact: boolean;
}

// Self-sized content view (no motion / no layoutId). The shell crossfades whole
// views, so this just renders the collapsed pill content at its natural size.
export function AgentIslandCollapsed({
  name,
  orbState,
  statusLabel,
  error,
  compact,
}: AgentIslandCollapsedProps) {
  const showStatus = statusLabel && statusLabel !== "alive";
  return (
    <div
      className={cn(
        "flex h-8 min-w-0 max-w-[min(100vw-2rem,280px)] items-center gap-1.5 px-5",
        compact && "max-sm:max-w-[calc(100vw-13rem)] max-sm:px-3",
      )}
    >
      <div className="flex shrink-0 items-center justify-center">
        <Orb
          state={orbState}
          size={28}
          suppressMotion
          label={`${name}: ${statusLabel || orbState}`}
        />
      </div>
      <div className="relative -top-px flex min-w-0 flex-1 items-baseline gap-1.5">
        <span
          className={cn(
            "min-w-0 truncate font-serif text-base font-medium leading-tight tracking-tight sm:text-lg",
            compact && "max-w-24 shrink-0 sm:max-w-none",
          )}
        >
          {name}
        </span>
        {showStatus && (
          <span
            className={cn(
              "whitespace-nowrap text-xs",
              compact ? "min-w-0 truncate" : "shrink-0",
              error ? "text-destructive" : "text-muted-foreground",
            )}
          >
            {statusLabel}
          </span>
        )}
      </div>
      {/* persistent live region so screen readers hear status changes when collapsed */}
      <span className="sr-only" aria-live="polite" aria-atomic="true">
        {statusLabel}
      </span>
    </div>
  );
}
