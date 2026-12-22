import type { ReactNode } from "react";

import type { Tone } from "../tone";
import { cn } from "./cn";

const TONE_TEXT: Record<Tone, string> = {
  ok: "text-ok",
  warn: "text-warn",
  err: "text-destructive",
  muted: "text-muted-foreground",
};

export interface StatRowProps {
  label: ReactNode;
  /** The reading; the caller passes a dash for an absent or stale one. */
  value: ReactNode;
  tone?: Tone;
  /** Numbers and ids are mono (the default); words are not. */
  mono?: boolean;
  /** A second, quieter line under the label. */
  hint?: ReactNode;
  className?: string;
}

/** One label and its reading, ruled off from the next row. */
export function StatRow({ label, value, tone, mono = true, hint, className }: StatRowProps) {
  return (
    <div className={cn("flex items-baseline justify-between gap-3 border-b border-border/50 py-1.5 last:border-b-0", className)}>
      <span className="text-xs text-muted-foreground">
        {label}
        {hint ? <span className="block text-subtle">{hint}</span> : null}
      </span>
      <span
        className={cn(
          "min-w-0 text-right text-sm [overflow-wrap:anywhere]",
          mono && "font-mono tabular-nums",
          tone && TONE_TEXT[tone],
        )}
      >
        {value}
      </span>
    </div>
  );
}
