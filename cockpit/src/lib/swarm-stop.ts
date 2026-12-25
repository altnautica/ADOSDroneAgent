// The swarm stop from this node's own cockpit: who is in the swarm, and the
// requests that stop it, pause every drone and resume it.
//
// A ground station reaches every slot it issued through its own relay route,
// so it can pause each one. A drone's cockpit reaches only its own agent: the
// latch it sets spreads over the swarm radio, and the other slots are judged by
// what their beacons say.

import { ApiError, apiFetch, errorDetail } from "@ados/web-shared/api-fetch.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { parseSwarmStop, parseSwarmStopAnswer, type SlotStopReading } from "@ados/web-shared/hud/swarm-stop.ts";

export interface SwarmSlot {
  slot: number;
  deviceId: string | null;
  /** This node's own slot. */
  self: boolean;
  /** What its newest beacon says; null when none is heard. */
  reading: SlotStopReading | null;
}

export interface SwarmView {
  /** Every slot issued or heard, ascending. */
  slots: SwarmSlot[];
  /** The stop this node holds; null when its swarm bus is not running. */
  held: { latched: boolean; epoch: number } | null;
}

function rowsOf(raw: unknown): Record<string, unknown>[] {
  return Array.isArray(raw) ? raw.filter((r): r is Record<string, unknown> => typeof r === "object" && r !== null) : [];
}

/** `GET /api/swarm/neighbors` as the stop needs it; null when this node runs no
 *  swarm bus. */
export function parseSwarmView(raw: unknown): SwarmView | null {
  if (typeof raw !== "object" || raw === null) return null;
  const doc = raw as Record<string, unknown>;
  if (typeof doc.fleet_id !== "number") return null;
  const held = parseSwarmStop(doc.swarm_stop);
  const bySlot = new Map<number, SwarmSlot>();
  for (const r of rowsOf(doc.slots)) {
    if (typeof r.slot !== "number") continue;
    bySlot.set(r.slot, { slot: r.slot, deviceId: typeof r.device_id === "string" ? r.device_id : null, self: false, reading: null });
  }
  for (const r of rowsOf(doc.neighbors)) {
    if (typeof r.slot !== "number") continue;
    bySlot.set(r.slot, {
      slot: r.slot,
      deviceId: typeof r.device_id === "string" ? r.device_id : (bySlot.get(r.slot)?.deviceId ?? null),
      self: false,
      reading: {
        latched: r.stop_latched === true,
        epoch: typeof r.stop_epoch === "number" ? r.stop_epoch : 0,
        // A row that does not say it is on the ground may be in the air.
        airborne: r.airborne !== false,
        ghost: r.ghost === true,
        ageMs: typeof r.age_ms === "number" ? r.age_ms : Infinity,
      },
    });
  }
  // A ground station is slot 0 and flies nothing.
  if (typeof doc.slot === "number" && doc.slot > 0) {
    const own = (doc.own ?? {}) as Record<string, unknown>;
    bySlot.set(doc.slot, {
      slot: doc.slot,
      deviceId: null,
      self: true,
      reading: held && { ...held, airborne: own.airborne !== false, ghost: false, ageMs: 0 },
    });
  }
  return { slots: [...bySlot.values()].sort((a, b) => a.slot - b.slot), held };
}

/** Whether there is a swarm to stop: another drone beside this node, or a stop
 *  still held. */
export function inSwarm(view: SwarmView | null): boolean {
  return view !== null && (view.held?.latched === true || view.slots.some((s) => !s.self));
}

export function getSwarmView(signal?: AbortSignal): Promise<SwarmView | null> {
  return apiFetch<unknown>("/api/swarm/neighbors", { signal }).then(parseSwarmView);
}

/** The base path of the agent that flies `slot`, or null when this node has no
 *  way to it. */
export function slotBase(slot: SwarmSlot, groundStation: boolean): string | null {
  if (slot.self) return "";
  if (!groundStation || slot.deviceId === null) return null;
  return `/api/v1/ground-station/relay-proxy/${encodeURIComponent(slot.deviceId)}`;
}

/** Send the stop or the resume to one agent (`""` is this node's own). */
export async function postSwarm(base: string, verb: "stop" | "resume"): Promise<{ epoch: number; onAir: boolean }> {
  const answer = parseSwarmStopAnswer(await apiFetch<unknown>(`${base}/api/swarm/${verb}`, { method: "POST", body: {} }));
  if (!answer) throw new Error("no response");
  return answer;
}

/** The words for why a request failed. */
export function swarmFailure(error: unknown): string {
  if (error instanceof ApiError) return errorDetail(error.body, error.message);
  return refusalText("no response");
}

/** Run one flight command on one agent and return why it was refused, or null
 *  when the pilot, or the flight controller, took it. */
export async function flightCommand(base: string, cmd: "pausemission" | "swarmresume"): Promise<string | null> {
  const answer = await apiFetch<{
    via?: string;
    status?: string;
    message?: string;
    ack?: { accepted?: boolean; statustext?: string; result_name?: string } | null;
  }>(`${base}/api/command`, { method: "POST", body: { cmd, args: [] } });
  if (answer.via === "pilot") {
    if (answer.status === "ok") return null;
    const code = /^pilot refused \S+: (.+)$/.exec(answer.message ?? "")?.[1];
    return refusalText(code);
  }
  if (answer.ack?.accepted === true) return null;
  return answer.ack?.statustext ?? answer.ack?.result_name ?? refusalText("no response");
}
