// The pure half of the System screen: how a service reads, and which confirm
// gesture each box-level action needs. Kept apart from the screen so the rules
// are testable without a DOM.

import type { ServiceEntry } from "@ados/web-shared/api/services.ts";
import type { Tone } from "@ados/web-shared/tone.ts";

/** The dot tone for a unit: running is ok, a failed unit is an error, anything
 *  else (inactive, activating) is a warning. */
export function serviceTone(s: ServiceEntry): Tone {
  if (s.state === "failed" || s.sub_state === "failed") return "err";
  if (s.active === true || s.state === "active") return "ok";
  return "warn";
}

/** A short unit name without the `ados-`/`.service` decoration. */
export function shortServiceName(name: string): string {
  return name.replace(/^ados-/, "").replace(/\.service$/, "");
}

/** The hottest reported temperature, or null when none is reported. */
export function maxTemp(temps: Record<string, number> | null | undefined): number | null {
  const vals = Object.values(temps ?? {}).filter((v) => typeof v === "number" && Number.isFinite(v));
  return vals.length ? Math.max(...vals) : null;
}

/** Box-level operations and the confirm gesture each requires (CS-6). Both
 *  take the node, or a part of it, down, so neither is ever a plain tap. */
export type SystemAction = "reboot" | "restart-service";

/** The confirm tiers the system screen uses (CS-6). */
export type ConfirmGesture = "tap" | "hold" | "guarded";

export const SYSTEM_ACTION_GESTURE: Record<SystemAction, ConfirmGesture> = {
  reboot: "guarded",
  "restart-service": "guarded",
};
