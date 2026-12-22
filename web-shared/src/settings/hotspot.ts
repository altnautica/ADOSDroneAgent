// The Hotspot settings page: what a flip of the access-point switch does.
//
// Turning it on takes over the Wi-Fi radio and drops a client link, possibly
// the one this browser came in on. It commits at once only when the agent says
// no client is connected; a connected or unread client link asks first.

import type { WifiStatus } from "../api/types";

export type HotspotStep = { kind: "commit"; enabled: boolean } | { kind: "confirm" };

export function hotspotToggle(next: boolean, client: Pick<WifiStatus, "connected"> | null | undefined): HotspotStep {
  if (next && client?.connected !== false) return { kind: "confirm" };
  return { kind: "commit", enabled: next };
}
