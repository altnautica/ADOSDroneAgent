// `GET /api/telemetry`: the router's live vehicle snapshot (attitude in
// radians, battery, GPS, position). Every field is absent or null until the FC
// reports it; nothing here is defaulted. One cache entry for every reader.

import { useQuery } from "@tanstack/react-query";

import { resourceQueryOptions } from "@/hooks/use-resource";
import type { ServoPortReading } from "@ados/web-shared/telemetry/channels.ts";
import { withCurrentPosition } from "@ados/web-shared/telemetry/position.ts";

export const VEHICLE_TELEMETRY_POLL_MS = 1_000;

export interface VehicleTelemetry {
  armed?: boolean | null;
  mode?: string | null;
  attitude?: { roll?: number | null; pitch?: number | null; yaw?: number | null };
  battery?: { voltage?: number | null; current?: number | null; remaining?: number | null };
  gps?: { fix_type?: number | null; satellites?: number | null; eph?: number | null };
  /** How old `position` is; null when the FC never sent one. */
  position_age_ms?: number | null;
  /** Absent once older than `POSITION_FRESH_MS`. */
  position?: { lat?: number | null; lon?: number | null; alt_rel?: number | null };
  /** RC input pulse widths (µs), channel 1 first; 0 is an absent channel. */
  rc?: { channels?: number[]; rssi?: number | null };
  /** Servo and motor outputs, one entry per port; empty until reported. */
  servo_outputs?: ServoPortReading[];
  /** VFR_HUD ground speed and climb rate (+ up), m/s. */
  velocity?: { groundspeed?: number | null; climb?: number | null };
  /** Distance to home (m), when the agent supplies it. */
  home_distance?: number | null;
  /** The FC's home position, absent until it reported one. */
  home?: { lat_e7?: number | null; lon_e7?: number | null } | null;
  /** LOCAL_POSITION_NED (m) and its age, null until the FC sent one. The
   *  agent passes it through until it is 5 s old. */
  local_position?: { x: number; y: number; age_ms?: number | null } | null;
  /** The vehicle's own stamps; one moving says the readings are current. */
  last_update?: string | null;
  last_heartbeat?: string | null;
  /** The FC's PreArm/Arm STATUSTEXT from the last 10 s; absent while the FC link is down. */
  prearm?: string[];
  /** EKF_STATUS_REPORT flags and their age, or null before the first. */
  ekf?: { flags: number; age_ms: number } | null;
}

export function useVehicleTelemetry() {
  return useQuery({
    ...resourceQueryOptions<VehicleTelemetry>("vehicle-telemetry", "/api/telemetry", VEHICLE_TELEMETRY_POLL_MS),
    select: withCurrentPosition,
  });
}
