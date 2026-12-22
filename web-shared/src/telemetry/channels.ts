/** Pulse widths in microseconds, channel 1 first. 0 or null is a channel the
 *  source does not report or does not drive. */
export type PulseWidths = readonly (number | null)[];

/** The channels up to the last one reported: a source pads its list with zeros
 *  for channels that do not exist. An absent channel between live ones stays,
 *  drawn as absent, so every channel keeps its number. */
export function reportedChannels(values: PulseWidths | null | undefined): PulseWidths {
  if (!values) return [];
  let end = values.length;
  while (end > 0 && !((values[end - 1] ?? 0) > 0)) end -= 1;
  return values.slice(0, end);
}

/** One output port of `servo_outputs` in `GET /api/telemetry`. */
export interface ServoPortReading {
  port: number;
  pwm_us: PulseWidths;
  /** Since the flight controller last reported the port. */
  age_ms: number;
}

/** A port not reported for this long is not what the outputs do now. */
export const SERVO_STALE_MS = 3000;

/** The port's pulse widths while they are current, else none. */
export function currentOutputs(p: ServoPortReading): PulseWidths {
  return p.age_ms <= SERVO_STALE_MS ? p.pwm_us : [];
}
