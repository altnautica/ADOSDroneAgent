/** The agent keeps the last position the flight controller sent and says how
 *  old it is. Older than this it no longer says where the vehicle is. */
export const POSITION_FRESH_MS = 5000;

/** A GNSS fix type (`GPS_FIX_TYPE`) from 2 up places the vehicle. */
const FIX_2D = 2;

interface PositionReading {
  /** Null when the flight controller never sent a position. */
  position_age_ms?: number | null;
  position?: unknown;
  home_distance?: number | null;
  gps?: { fix_type?: number | null };
}

/** The snapshot without a position that is no longer current, so that no
 *  coordinate, height, heading, home distance or map marker shows a frozen one.
 *  With no GNSS fix the agent measures the home distance from the fresh local
 *  position instead, and it stays. */
export function withCurrentPosition<T extends PositionReading>(t: T): T {
  if (t.position_age_ms != null && t.position_age_ms <= POSITION_FRESH_MS) return t;
  const fromGnss = (t.gps?.fix_type ?? 0) >= FIX_2D;
  return { ...t, position: undefined, home_distance: fromGnss ? null : t.home_distance };
}
