// The Vision panel's state rules, apart from its components: what the engine
// card shows, how a restart of the vision unit resolves, and a layer row's
// live status.

import { apiFetch, ApiError, SLOW_TIMEOUT_MS } from "@ados/web-shared/api-fetch.ts";
import { HIDE_AFTER_MS } from "@ados/web-shared/hud/layer-engine.ts";
import type { VisionEngineStatus } from "@/stores/layer-chips-store";

/** How long a start (or restart) of the vision unit may take. */
export const VISION_START_MS = 30_000;
/** How long the agent takes to come back and start vision after its restart. */
export const AGENT_RESTART_MS = 45_000;

export type EnginePending =
  | { kind: "starting" | "agent_restarting"; since: number }
  | { kind: "needs_agent_restart" }
  | null;

export type EngineCardState =
  | "running"
  | "starting"
  | "off"
  | "unreachable"
  | "unavailable"
  | "no_runtime"
  | "needs_agent_restart"
  | "agent_restarting"
  | "start_timeout"
  | "checking";

/** Whether a status read shows the engine running a usable backend. */
export function engineRunning(status: VisionEngineStatus | null, error: boolean): boolean {
  return status !== null && !error && status.backend_state !== "unavailable";
}

/** Whether a status read shows a backend this agent build does not include,
 *  which no restart can bring up. */
export function runtimeMissing(status: VisionEngineStatus | null, error: boolean): boolean {
  return status !== null && !error && status.backend_runtime_missing === true;
}

/** Whether the engine runs `cameraId`, from its status read: a demand lease
 *  on any other camera is refused, so none is sent. False before a read and
 *  when the read names no cameras. */
export function engineHasCamera(status: VisionEngineStatus | null, error: boolean, cameraId: string): boolean {
  return !error && status?.detection?.cameras != null && cameraId in status.detection.cameras;
}

/** What the card shows, from the stored flag, the last status read and the
 *  action in flight. */
export function engineCardState(i: {
  enabled: boolean | null;
  status: VisionEngineStatus | null;
  error: boolean;
  pending: EnginePending;
  now: number;
}): EngineCardState {
  if (engineRunning(i.status, i.error)) return "running";
  if (runtimeMissing(i.status, i.error)) return "no_runtime";
  const p = i.pending;
  if (p?.kind === "starting") return i.now - p.since < VISION_START_MS ? "starting" : "start_timeout";
  if (p?.kind === "agent_restarting") return i.now - p.since < AGENT_RESTART_MS ? "agent_restarting" : "start_timeout";
  if (p?.kind === "needs_agent_restart") return "needs_agent_restart";
  if (i.enabled === false) return "off";
  if (i.status !== null && !i.error) return "unavailable";
  if (i.error) return "unreachable";
  return "checking";
}

/** Restart the vision unit. Resolves "ok", "refused" (the agent does not
 *  restart that unit through its API) or throws the failure. */
export async function restartVisionUnit(): Promise<"ok" | "refused"> {
  try {
    const r = await apiFetch<{ status?: string; message?: string }>("/api/services/ados-vision/restart", { method: "POST", timeoutMs: SLOW_TIMEOUT_MS, body: {} });
    if (r?.status === "ok") return "ok";
    if (typeof r?.message === "string" && r.message.startsWith("Unknown service")) return "refused";
    throw new Error(r?.message ?? "restart failed");
  } catch (e) {
    if (e instanceof ApiError && (e.status === 403 || e.status === 404)) return "refused";
    throw e;
  }
}

/** A layer's live state: frames arriving, none for {@link HIDE_AFTER_MS}, or
 *  the engine that makes them is off. */
export type LayerLiveState = "receiving" | "no_data" | "engine_off";

export function layerLiveState(seenAt: number, hasData: boolean, now: number, engineUp: boolean | null): LayerLiveState {
  if (engineUp === false) return "engine_off";
  return hasData && now - seenAt < HIDE_AFTER_MS ? "receiving" : "no_data";
}

/** An installed vision model (`GET /api/vision/models` `installed`). A file a
 *  registry entry names carries its `task` and `registry_id`; a file no
 *  registry entry names (the registry was never fetched) carries neither. */
export interface InstalledModel {
  id: string;
  task?: string;
  registry_id?: string;
}

export interface ModelsList {
  installed: InstalledModel[];
  active: string | null;
}

/** Model names of the engine's other roles: depth (MiDaS, DPT, ZoeDepth,
 *  Depth Anything), re-identification (OSNet), segmentation and tracking. */
const NOT_A_DETECTOR = /depth|midas|dpt|zoe|re_?id|osnet|seg|track/i;

/** The models the detector picker offers: those whose task is detection, or,
 *  for a file with no task, whose name is not a depth, re-id, segmentation
 *  or tracking model's. */
export function detectorCandidates(installed: readonly InstalledModel[]): InstalledModel[] {
  return installed.filter((m) => (m.task === undefined ? !NOT_A_DETECTOR.test(m.id) : m.task.toLowerCase() === "detection"));
}

/** The detection model the running engine reports, or null. */
export function runningDetector(engine: VisionEngineStatus | null): string | null {
  return engine?.models.find((m) => m.kind.toLowerCase() === "detection")?.id ?? null;
}

/** The installed id of the detector in use: the one chosen (`active`), else
 *  the engine's running detection model, matched by id or by the registry
 *  id; null when neither names an installed detector. */
export function selectedDetector(list: ModelsList, running: string | null): string | null {
  const candidates = detectorCandidates(list.installed);
  for (const want of [list.active, running]) {
    if (!want) continue;
    const hit = candidates.find((m) => m.id === want || m.registry_id === want);
    if (hit) return hit.id;
  }
  return null;
}
