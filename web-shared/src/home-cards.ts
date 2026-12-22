// The pure rules behind the node cards both home surfaces draw (the dashboard
// Home and the cockpit System screen): the FC card's state, the video
// pipeline's idle reason, and what a card says before its read has data.

import type { HardwareCheckItem } from "./agent-api.generated";
import { mspVariant, type MspVariant } from "./api/fc-firmware";
import type { FcSnapshot } from "./api/types";
import { toNodeMs } from "./node-clock";
import type { Tone } from "./tone";

/** What the FC card can honestly show.
 *  - `connecting`: no snapshot yet.
 *  - `msp`: a Betaflight/iNav FC identified over serial (no MAVLink heartbeat).
 *  - `absent`: no FC on the link.
 *  - `mavlink`: a MAVLink FC; `waiting` until its first heartbeat lands. */
export type FcView =
  | { kind: "connecting" }
  | { kind: "msp"; variant: MspVariant }
  | { kind: "absent" }
  | { kind: "mavlink"; waiting: boolean };

export function fcView(fc: FcSnapshot | null | undefined, hasSnapshot: boolean, fcVariant: string | null | undefined): FcView {
  if (!hasSnapshot) return { kind: "connecting" };
  const variant = mspVariant(fcVariant);
  if (!fc?.connected && variant) return { kind: "msp", variant };
  if (!fc?.connected) return { kind: "absent" };
  return { kind: "mavlink", waiting: fc.last_heartbeat == null };
}

/** Why the video pipeline shows no picture, as a `video.panel.*` key, or null
 *  while it is running. A ground station waits on the drone's WFB stream
 *  first; a drone on its camera, then on a stream URL. */
export function videoIdleReason(input: {
  pipelineState: string | null | undefined;
  isGround: boolean;
  wfbPackets: number | null | undefined;
  haveStreamUrl: boolean;
}): "waitingForWfb" | "noCamera" | "noStream" | "pipelineIdle" | null {
  if (input.isGround && !((input.wfbPackets ?? 0) > 0)) return "waitingForWfb";
  if (input.pipelineState === "running") return input.haveStreamUrl ? null : "noStream";
  if (input.pipelineState === "no_camera") return "noCamera";
  return input.haveStreamUrl ? "pipelineIdle" : "noStream";
}

/** What a card says in place of its rows: `failed` when the read failed with
 *  nothing kept, `loading` before the first answer, null once it has data. A
 *  failed read never reads as "still scanning" or "none". */
export function readNotice(hasData: boolean, failed: boolean): "loading" | "failed" | null {
  if (hasData) return null;
  return failed ? "failed" : "loading";
}

/** A hardware check older than this is marked stale. */
const HARDWARE_STALE_MS = 5 * 60 * 1000;

export interface HardwareView {
  /** Required items first, each group in the agent's order. */
  items: HardwareCheckItem[];
  /** Epoch ms of the last check, null before the first. */
  lastRunMs: number | null;
  stale: boolean;
}

export function hardwareView(
  check: { items?: HardwareCheckItem[]; last_run?: string | null } | null | undefined,
  nowMs: number,
): HardwareView {
  const items = check?.items ?? [];
  const lastRunMs = check?.last_run ? Date.parse(check.last_run) : null;
  return {
    items: [...items.filter((i) => i.required), ...items.filter((i) => !i.required)],
    lastRunMs,
    stale: lastRunMs !== null && toNodeMs(nowMs) - lastRunMs > HARDWARE_STALE_MS,
  };
}

/** The tone of a hardware item's state word. */
export const HARDWARE_TONE: Record<HardwareCheckItem["state"], Tone> = {
  ok: "ok",
  warning: "warn",
  missing: "err",
  checking: "muted",
  unknown: "muted",
};
