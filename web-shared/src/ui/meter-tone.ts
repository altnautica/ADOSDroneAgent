import type { Tone } from "../tone";

/** The tone of a meter that is worse the fuller it gets. */
export function meterTone(pct: number, warnAt = 75, errAt = 90): Tone {
  return pct >= errAt ? "err" : pct >= warnAt ? "warn" : "ok";
}

/** The tone of a battery's remaining charge; muted when unknown. */
export function batteryTone(pct: number | null | undefined): Tone {
  if (pct == null) return "muted";
  return pct <= 15 ? "err" : pct <= 30 ? "warn" : "ok";
}
