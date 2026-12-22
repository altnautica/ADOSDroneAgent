import type { ReactNode } from "react";

import { sparkPoints, type TimePoint } from "../time-series";
import type { Tone } from "../tone";
import { cn } from "./cn";

const W = 120;
const H = 32;

const STROKE: Record<Tone | "accent", string> = {
  accent: "text-primary",
  ok: "text-ok",
  warn: "text-warn",
  err: "text-destructive",
  muted: "text-muted-foreground",
};

export interface SparklineProps {
  points: readonly TimePoint[];
  /** The clock the right edge stands for; a dead source's trace scrolls off. */
  nowMs: number;
  tone?: Tone | "accent";
  className?: string;
}

/** The last minute of a reading as a plain SVG trace. */
export function Sparkline({ points, nowMs, tone = "accent", className }: SparklineProps) {
  return (
    <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" className={cn("h-10 w-full", STROKE[tone], className)} aria-hidden>
      <polyline
        points={sparkPoints(points, nowMs / 1000, W, H)}
        fill="none"
        stroke="currentColor"
        strokeWidth={1.5}
        strokeLinejoin="round"
        vectorEffect="non-scaling-stroke"
      />
    </svg>
  );
}

export interface SparkStatProps extends SparklineProps {
  label: string;
  /** The current value, or a dash once its source has gone. */
  value: string;
  unit: string;
  /** What the trace covers ("last 60s"). */
  span: ReactNode;
}

/** A headline reading over its last minute. */
export function SparkStat({ label, value, unit, span, tone, ...trace }: SparkStatProps) {
  return (
    <div className="flex h-full min-w-0 flex-col gap-2 rounded-lg border border-border bg-card px-4 pb-3 pt-3" data-card="">
      <div className="flex items-baseline justify-between gap-2 text-xs text-muted-foreground">
        <span>{label}</span>
        <span className="text-subtle">{span}</span>
      </div>
      <div className="flex items-baseline gap-1">
        <span className={cn("font-mono text-xl font-medium leading-none tabular-nums", tone === "err" && "text-destructive")}>{value}</span>
        <span className="text-xs text-muted-foreground">{unit}</span>
      </div>
      <Sparkline tone={tone} {...trace} />
    </div>
  );
}
