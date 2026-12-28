// The drone this node's cockpit flies (`GET /api/v1/pilot/target`). On a ground
// station it is the drone selected there, or the only registered one, and every
// pilot frame names it by its device id. On a drone's own cockpit nothing is
// named: the node it is served from is the drone.

import { create } from "zustand";

import { TARGET_REQUIRED, TARGET_UNKNOWN } from "@ados/web-shared/pilot-wire.ts";

export const PILOT_TARGET_PATH = "/api/v1/pilot/target";

export interface PilotTargetState {
  /** This node is a ground station that has answered; false on a drone and
   *  before the first answer. */
  groundStation: boolean;
  /** The `target_device` of every frame, or null with no drone to fly. */
  deviceId: string | null;
  /** Why nothing may be sent (a refusal code), or null. */
  block: string | null;
}

export const usePilotTargetStore = create<PilotTargetState>(() => ({
  groundStation: false,
  deviceId: null,
  block: null,
}));

/** The refusal code that says why the ground station names no drone. */
const NO_TABLE = "target_no_table";
const BLOCK_CODES: Readonly<Record<string, string>> = {
  no_fleet_table: NO_TABLE,
  no_drone: "target_no_drone",
  none_selected: TARGET_REQUIRED,
};

/** One answer of the route, or null when it is not one. */
export function parsePilotTarget(raw: unknown): PilotTargetState | null {
  if (typeof raw !== "object" || raw === null) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.ground_station !== "boolean") return null;
  if (!r.ground_station) return { groundStation: false, deviceId: null, block: null };
  if (typeof r.block !== "string" && typeof r.device_id === "string" && r.device_id !== "") {
    return { groundStation: true, deviceId: r.device_id, block: null };
  }
  const block = typeof r.block === "string" ? BLOCK_CODES[r.block] : undefined;
  return { groundStation: true, deviceId: null, block: block ?? TARGET_UNKNOWN };
}

/** Take one answer, telling readers only when it changed. A control service that
 *  restarts has no fleet table for some seconds, and then cannot say which drone
 *  is the only one. That says nothing about the aircraft, and closing the link
 *  would start its link-loss action: the drone flown until now stays. */
export function takePilotTarget(raw: unknown): void {
  const next = parsePilotTarget(raw);
  if (next === null) return;
  const cur = usePilotTargetStore.getState();
  if (cur.deviceId !== null && next.block === NO_TABLE) return;
  if ((Object.keys(next) as (keyof PilotTargetState)[]).some((k) => next[k] !== cur[k])) {
    usePilotTargetStore.setState(next);
  }
}
