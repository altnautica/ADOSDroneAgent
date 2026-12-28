// Which of a fleet drone's streams the Feed plays, and what taking the station's
// controls to another drone asks first.

import type { FleetMember } from "@ados/web-shared/api/fleet-links.ts";

/** How long one ask for full quality holds, and how often it is repeated. */
export const FOCUS_TTL_S = 30;
export const FOCUS_RENEW_MS = 10_000;

/** The path `/whep?camera=` plays for `member`: full quality while it is the
 *  drone in focus, else its always-on stream. */
export function fleetPicture(member: FleetMember | null, focused: string | null): string | null {
  if (!member) return null;
  const main = member.device_id === focused ? member.video.main_path : null;
  return main ?? member.video.grid_path;
}

/** Whether to ask before the controls leave the drone they are on: it is armed
 *  and there is something to fly it with here. */
export function asksBeforeLeaving(from: FleetMember | null, to: string, controls: boolean): boolean {
  return controls && from !== null && from.armed === true && from.device_id !== to;
}
