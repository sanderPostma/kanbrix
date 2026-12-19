import { useId } from "react";
import { cn } from "../lib/utils";
import { percentOf } from "../lib/importText";

/** One line of progress with its bar. Without a total the bar has no end. */
export function ImportProgressBar({ label, done, total }: { label: string; done: number; total: number | null }) {
  const id = useId();
  const percent = percentOf(done, total);
  const known = percent !== null && total !== null;
  return (
    <div className="space-y-1.5">
      <p id={id} className="text-sm text-foreground">{label}</p>
      <div
        role="progressbar"
        aria-labelledby={id}
        aria-valuemin={0}
        aria-valuemax={known ? total : undefined}
        aria-valuenow={known ? done : undefined}
        className="h-2 overflow-hidden rounded-full bg-secondary"
      >
        <div
          className={cn(
            "h-full rounded-full transition-[width] duration-500",
            // Stripes say "no end in sight"; a plain full bar would read as done.
            known
              ? "bg-primary"
              : "w-full bg-[repeating-linear-gradient(135deg,hsl(var(--primary)/0.55)_0_6px,transparent_6px_12px)]",
          )}
          style={known ? { width: `${percent}%` } : undefined}
        />
      </div>
    </div>
  );
}
