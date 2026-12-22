import { DASH } from "../../format";

const MIN_US = 900;
const MAX_US = 2100;
const TRACK_H = 72;
const MID_Y = TRACK_H * (1 - (1500 - MIN_US) / (MAX_US - MIN_US));

export interface PwmBarsProps {
  /** Pulse widths in microseconds, channel 1 first; 0 or null is a channel the
   *  source does not report or does not drive. */
  values: readonly (number | null)[];
  /** Names the bar of channel `n` (from 1). */
  channelLabel: (n: number) => string;
}

/** One vertical bar per output or input channel, 900 to 2100 µs, with the
 *  1500 µs centre marked. */
export function PwmBars({ values, channelLabel }: PwmBarsProps) {
  return (
    <ul className="grid grid-cols-[repeat(auto-fit,minmax(2.75rem,1fr))] gap-2">
      {values.map((us, i) => {
        const known = us !== null && us > 0;
        const h = known ? (TRACK_H * (Math.max(MIN_US, Math.min(MAX_US, us)) - MIN_US)) / (MAX_US - MIN_US) : 0;
        return (
          <li key={i} className="flex min-w-0 flex-col items-center gap-1">
            <svg viewBox={`0 0 16 ${TRACK_H}`} className="h-[4.5rem] w-4" aria-hidden>
              <rect x="0.5" y="0.5" width="15" height={TRACK_H - 1} rx="3" className="fill-muted stroke-border-strong" strokeDasharray={known ? undefined : "3 3"} />
              <rect x="2" y={TRACK_H - h} width="12" height={h} rx="2" className="fill-primary" />
              <line x1="0" x2="16" y1={MID_Y} y2={MID_Y} className="stroke-foreground/60" strokeWidth="1" />
            </svg>
            <span className="font-mono text-xs tabular-nums">{known ? us : DASH}</span>
            <span className="text-xs text-muted-foreground">{channelLabel(i + 1)}</span>
          </li>
        );
      })}
    </ul>
  );
}
