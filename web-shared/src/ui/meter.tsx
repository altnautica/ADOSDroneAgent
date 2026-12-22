import type { ReactNode } from "react";

import type { Tone } from "../tone";
import { cn } from "./cn";
import { meterTone } from "./meter-tone";

const FILL: Record<Tone, string> = {
  ok: "bg-primary",
  warn: "bg-warn",
  err: "bg-destructive",
  muted: "bg-muted-foreground",
};

export interface MeterProps {
  /** The reading; null when unknown, drawn as an empty dashed track. */
  value: number | null | undefined;
  max?: number;
  /** Shown over the bar, with `display` on the right. Omit for a bare bar. */
  label?: ReactNode;
  display?: ReactNode;
  /** Names the bar for a screen reader. */
  ariaLabel: string;
  /** Overrides the tone the thresholds give. */
  tone?: Tone;
  /** Percent of `max` at which the bar turns to warning and to error. */
  warnAt?: number;
  errAt?: number;
  className?: string;
}

/** A labelled fill bar: used over total, with the tone stepping as it fills. */
export function Meter({ value, max = 100, label, display, ariaLabel, tone, warnAt = 75, errAt = 90, className }: MeterProps) {
  const known = value != null && Number.isFinite(value) && max > 0;
  const pct = known ? Math.max(0, Math.min(100, (value / max) * 100)) : 0;
  const fill = tone ?? meterTone(pct, warnAt, errAt);
  return (
    <div className={cn("flex w-full flex-col gap-1.5", className)}>
      {label != null || display != null ? (
        <div className="flex items-baseline justify-between gap-3">
          <span className="text-xs text-muted-foreground">{label}</span>
          <span className="font-mono text-sm tabular-nums">{display}</span>
        </div>
      ) : null}
      {known ? (
        <div
          role="meter"
          aria-label={ariaLabel}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round(pct)}
          data-tone={fill}
          className="h-1.5 w-full overflow-hidden rounded-full bg-border"
        >
          <div
            className={cn("h-full origin-left rounded-full transition-transform duration-quick", FILL[fill])}
            style={{ transform: `scaleX(${pct / 100})` }}
          />
        </div>
      ) : (
        <div className="h-1.5 w-full rounded-full border border-dashed border-border-strong" data-unknown="" />
      )}
    </div>
  );
}
