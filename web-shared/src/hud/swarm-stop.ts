// Whether a swarm stop reached one drone, decided in one place for every
// surface that sends it.
//
// A stop is two things per drone. The latch (`POST /api/swarm/stop`, spread
// over the swarm radio) keeps the swarm layer from moving it. Pause ends
// whatever else is flying it: a goto, a skill, a mission. A slot counts as
// stopped only when both are shown to have landed, or when it is latched and
// on the ground. Everything else is "not confirmed", with the reason.

/** After this long without proof, a slot reads "not confirmed". It still
 *  turns to confirmed when the proof arrives late. */
export const STOP_CONFIRM_MS = 5000;

/** A beacon older than this proves nothing about the drone now. */
export const STOP_READING_FRESH_MS = 3000;

/** What one slot's newest beacon (or the node's own answer) says. */
export interface SlotStopReading {
  latched: boolean;
  epoch: number;
  airborne: boolean;
  /** Airborne when last heard and silent since. */
  ghost: boolean;
  ageMs: number;
}

/** What became of one request to one drone. `none`: nothing was sent, as no
 *  path to it is known here. */
export type StopSend =
  | { state: "none" }
  | { state: "sending" }
  | { state: "ok" }
  | { state: "failed"; reason: string };

export type SlotStopReason =
  | "silent"
  | "not_latched"
  | "resumed"
  | "pause_failed"
  | "pause_no_answer"
  | "pause_not_sent";

export interface SlotStopVerdict {
  state: "confirmed" | "waiting" | "not_confirmed";
  /** Why it is not confirmed; null otherwise. */
  reason: SlotStopReason | null;
  /** The drone's own words for a refused Pause. */
  detail: string | null;
}

export interface SlotStopInput {
  /** The epoch this stop got on the swarm radio; null: no node answered it. */
  epoch: number | null;
  /** The stop sent straight to this drone's own agent. */
  latch: StopSend;
  pause: StopSend;
  reading: SlotStopReading | null;
  /** Time since the stop was sent. */
  elapsedMs: number;
}

const refuse = (reason: SlotStopReason, detail: string | null = null): SlotStopVerdict => ({
  state: "not_confirmed",
  reason,
  detail,
});

export function slotStopVerdict(i: SlotStopInput): SlotStopVerdict {
  const heard = i.reading !== null && !i.reading.ghost && i.reading.ageMs < STOP_READING_FRESH_MS ? i.reading : null;
  const current = heard !== null && i.epoch !== null && heard.epoch >= i.epoch;
  // A newer, unlatched epoch: someone resumed the swarm after this stop.
  if (current && !heard.latched) return refuse("resumed");

  const latched = i.latch.state === "ok" || current;
  const landed = heard !== null && !heard.airborne;
  if (latched && (i.pause.state === "ok" || landed)) return { state: "confirmed", reason: null, detail: null };

  const inTime = i.elapsedMs < STOP_CONFIRM_MS;
  if (inTime && (!latched || i.pause.state === "sending")) return { state: "waiting", reason: null, detail: null };
  if (!latched) return refuse(heard === null ? "silent" : "not_latched");
  if (i.pause.state === "failed") return refuse("pause_failed", i.pause.reason);
  return refuse(i.pause.state === "none" ? "pause_not_sent" : "pause_no_answer");
}

/** The swarm stop a node reports for itself (`swarm_stop`), or null when its
 *  swarm bus is not running or the body carries none. */
export function parseSwarmStop(raw: unknown): { latched: boolean; epoch: number } | null {
  if (typeof raw !== "object" || raw === null) return null;
  const o = raw as Record<string, unknown>;
  return typeof o.latched === "boolean" && typeof o.epoch === "number" ? { latched: o.latched, epoch: o.epoch } : null;
}

/** The answer to `POST /api/swarm/stop` and `/api/swarm/resume`: the epoch it
 *  got, and whether the node's radio spread it. */
export function parseSwarmStopAnswer(raw: unknown): { epoch: number; onAir: boolean } | null {
  if (typeof raw !== "object" || raw === null) return null;
  const o = raw as Record<string, unknown>;
  return o.ok === true && typeof o.epoch === "number" ? { epoch: o.epoch, onAir: o.on_air === true } : null;
}
