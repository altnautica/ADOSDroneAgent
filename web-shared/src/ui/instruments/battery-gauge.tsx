import { DASH } from "../../format";
import type { Tone } from "../../tone";
import { batteryTone } from "../meter-tone";

const TONE: Record<Tone, string> = {
  ok: "text-ok",
  warn: "text-warn",
  err: "text-destructive",
  muted: "text-muted-foreground",
};

// The cell inside the outline, in viewBox units.
const CELL = { x: 5, y: 5, w: 106, h: 46 };

export interface BatteryGaugeProps {
  /** Remaining charge, percent; null when the vehicle does not report it. */
  remainingPct: number | null | undefined;
  /** The pack voltage, already formatted. */
  voltage: string;
  /** Names the gauge for a screen reader. */
  label: string;
  className?: string;
}

/** A battery outline filled to the remaining charge, with the charge and the
 *  pack voltage inside. An unknown charge draws a dashed, empty outline. */
export function BatteryGauge({ remainingPct, voltage, label, className }: BatteryGaugeProps) {
  const pct = remainingPct == null ? null : Math.max(0, Math.min(100, remainingPct));
  const text = pct === null ? DASH : `${Math.round(pct)}%`;
  return (
    <svg viewBox="0 0 124 56" role="img" aria-label={`${label}: ${text}, ${voltage}`} className={className}>
      <g className={TONE[batteryTone(pct)]}>
        <rect x="2" y="2" width="112" height="52" rx="7" fill="none" stroke="currentColor" strokeWidth="2" strokeDasharray={pct === null ? "5 4" : undefined} />
        <rect x="116" y="19" width="6" height="18" rx="2" fill="currentColor" />
        {pct !== null ? (
          <rect x={CELL.x} y={CELL.y} width={(CELL.w * pct) / 100} height={CELL.h} rx="4" fill="currentColor" fillOpacity="0.28" />
        ) : null}
      </g>
      <g className="fill-foreground font-mono" textAnchor="middle">
        <text x="58" y="28" fontSize="18" fontWeight="600">
          {text}
        </text>
        <text x="58" y="44" fontSize="12" className="fill-muted-foreground">
          {voltage}
        </text>
      </g>
    </svg>
  );
}
