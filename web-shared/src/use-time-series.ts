import { useState } from "react";

import { pushSample, type TimePoint } from "./time-series";

interface Series {
  readAtMs: number;
  points: readonly TimePoint[];
}

const EMPTY: Series = { readAtMs: 0, points: [] };

/** The last minute of `value`, one sample per read. `readAtMs` is the read's
 *  own stamp (`dataUpdatedAt`), so an unchanged value still adds its sample. */
export function useTimeSeries(readAtMs: number, value: number | null | undefined): readonly TimePoint[] {
  const [series, setSeries] = useState(EMPTY);
  if (readAtMs === 0 || readAtMs === series.readAtMs) return series.points;
  // A new read, folded in while rendering.
  const next = { readAtMs, points: pushSample(series.points, readAtMs / 1000, value) };
  setSeries(next);
  return next.points;
}
