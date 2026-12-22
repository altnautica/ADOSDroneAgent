// The last minute of a reading, kept for a sparkline. Samples carry the time
// they were read and leave by age, so a source polled every 5 s and one polled
// every second both show the same 60 s.

/** One sample, stamped with the epoch seconds it was read at. */
export interface TimePoint {
  time: number;
  value: number;
}

/** The window every sparkline shows. */
export const SPARK_WINDOW_S = 60;

/** `ring` with samples older than the window dropped and `value` appended. A
 *  missing reading appends nothing: a gap is not a zero. */
export function pushSample(
  ring: readonly TimePoint[],
  timeS: number,
  value: number | null | undefined,
  windowS = SPARK_WINDOW_S,
): readonly TimePoint[] {
  const kept = ring.filter((p) => p.time >= timeS - windowS);
  if (value == null || Number.isNaN(value)) return kept.length === ring.length ? ring : kept;
  return [...kept, { time: timeS, value }];
}

/** SVG polyline points in a `width`×`height` box, with `nowS` at the right
 *  edge and the window's start at the left. A flat series draws a mid-height
 *  line; fewer than two samples in the window draw nothing. */
export function sparkPoints(
  points: readonly TimePoint[],
  nowS: number,
  width: number,
  height: number,
  windowS = SPARK_WINDOW_S,
): string {
  const shown = points.filter((p) => p.time >= nowS - windowS);
  if (shown.length < 2) return "";
  let min = Infinity;
  let max = -Infinity;
  for (const p of shown) {
    min = Math.min(min, p.value);
    max = Math.max(max, p.value);
  }
  const span = max - min;
  return shown
    .map((p) => {
      const x = width * Math.min(1, 1 - (nowS - p.time) / windowS);
      const y = span === 0 ? height / 2 : height - ((p.value - min) / span) * height;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");
}
