// The Video panel's hold: while the panel is mounted with a stream to show and
// the page is visible, the drone stays on the `main` video tier (a radio drone
// otherwise boots on a 1 fps one), under this page's lease owner. The shared hold renews, retries and releases it
// (`@ados/web-shared/main-tier-hold`).

import { LEASE_OWNER } from "@/lib/lease-owner";
import { createMainTierHold } from "@ados/web-shared/main-tier-hold.ts";
import type { AgentProfile } from "@ados/web-shared/use-profile.ts";

export const PANEL_TIER_HOLD = createMainTierHold(LEASE_OWNER);

/** A ground station has no encoder of its own to hold (its route answers
 *  404); an unknown profile waits until it is known. */
export function panelWantsMainTier(canStream: boolean, profile: AgentProfile | null): boolean {
  return canStream && profile !== null && profile !== "ground_station";
}
