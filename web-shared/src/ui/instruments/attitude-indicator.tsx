import { useId } from "react";

import { DASH, fmtNum } from "../../format";

const C = 60;
const R = 54;
/** Viewbox units the horizon moves per degree of pitch. */
const PITCH_SCALE = 1.4;
const LADDER = [-30, -20, -10, 10, 20, 30];
const ROLL_TICKS = [-60, -45, -30, -20, -10, 0, 10, 20, 30, 45, 60];

export interface AttitudeIndicatorProps {
  /** Degrees; null when there is no live attitude. */
  rollDeg: number | null;
  pitchDeg: number | null;
  /** Names the instrument for a screen reader. */
  label: string;
  className?: string;
}

/** An artificial horizon. Without a live attitude it draws no horizon at all,
 *  so a level picture is never shown for an unknown one. */
export function AttitudeIndicator({ rollDeg, pitchDeg, label, className }: AttitudeIndicatorProps) {
  const clip = useId();
  const live = rollDeg !== null && pitchDeg !== null;
  const reading = live ? `${fmtNum(rollDeg, 0)}°, ${fmtNum(pitchDeg, 0)}°` : DASH;
  return (
    <svg viewBox="0 0 120 120" role="img" aria-label={`${label}: ${reading}`} className={className}>
      <clipPath id={clip}>
        <circle cx={C} cy={C} r={R} />
      </clipPath>
      {live ? (
        <g clipPath={`url(#${clip})`}>
          <g transform={`rotate(${-rollDeg} ${C} ${C}) translate(0 ${Math.max(-60, Math.min(60, pitchDeg)) * PITCH_SCALE})`}>
            <rect x="-90" y="-180" width="300" height={180 + C} className="fill-primary/25" />
            <rect x="-90" y={C} width="300" height="240" className="fill-serious/25" />
            <line x1="-90" x2="210" y1={C} y2={C} className="stroke-foreground" strokeWidth="1.2" />
            {LADDER.map((deg) => {
              const y = C - deg * PITCH_SCALE;
              return (
                <g key={deg}>
                  <line x1={C - 12} x2={C + 12} y1={y} y2={y} className="stroke-muted-foreground" strokeWidth="0.8" />
                  <text x={C + 15} y={y + 2.5} fontSize="7" className="fill-muted-foreground font-mono">
                    {Math.abs(deg)}
                  </text>
                </g>
              );
            })}
          </g>
        </g>
      ) : (
        <text x={C} y={C - 12} fontSize="16" textAnchor="middle" className="fill-muted-foreground font-mono">
          {DASH}
        </text>
      )}
      <circle cx={C} cy={C} r={R} fill="none" className="stroke-border-strong" strokeWidth="2" strokeDasharray={live ? undefined : "5 4"} />
      {ROLL_TICKS.map((deg) => (
        <line key={deg} x1={C} x2={C} y1={C - R} y2={C - R + (deg % 30 === 0 ? 7 : 4)} transform={`rotate(${deg} ${C} ${C})`} className="stroke-muted-foreground" strokeWidth="1" />
      ))}
      {live ? (
        <path d={`M ${C} ${C - R + 8} l 4 7 h -8 z`} transform={`rotate(${-rollDeg} ${C} ${C})`} className="fill-foreground" />
      ) : null}
      <path d={`M ${C - 26} ${C} h 14 l 5 5 M ${C + 26} ${C} h -14 l -5 5`} fill="none" className="stroke-warn" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round" />
      <circle cx={C} cy={C} r="1.8" className="fill-warn" />
    </svg>
  );
}
