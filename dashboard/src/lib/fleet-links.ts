// What the Links page makes of the fleet document: the polls and their
// freshness, and the readings that need a judgement before they are shown.

import { queryOptions } from "@tanstack/react-query";

import type { InviteNetwork } from "@ados/web-shared/agent-api.generated.ts";
import {
  getFleetInvite,
  getFleetMembers,
  type FleetInvite,
  type FleetMember,
  type FleetMembers,
} from "@ados/web-shared/api/fleet-links.ts";
import type { Tone } from "@ados/web-shared/tone.ts";
import { isLive, type QueryAge } from "@ados/web-shared/ui/freshness.ts";

export const FLEET_POLL_MS = 1_000;

// A failed read marks the table stale at once instead of being retried behind
// its back; the next poll is the retry. Coming back to the tab reads again
// without waiting for that poll.
const POLL = {
  refetchInterval: FLEET_POLL_MS,
  refetchIntervalInBackground: false,
  refetchOnWindowFocus: "always",
  staleTime: 0,
  retry: false,
} as const;

export const fleetMembersQuery = queryOptions({
  queryKey: ["fleet-members"],
  queryFn: ({ signal }) => getFleetMembers(signal),
  ...POLL,
});

export const fleetInviteQuery = queryOptions({
  queryKey: ["fleet-invite"],
  queryFn: ({ signal }) => getFleetInvite(signal),
  ...POLL,
});

/** Whether the last answer still describes the fleet. One slow poll does not
 *  make it stale; a failed one does. */
export function fleetIsLive(q: QueryAge, nowMs: number): boolean {
  return isLive(q, 2 * FLEET_POLL_MS, nowMs);
}

/** The time an invite has left in seconds, null without one or once it ended.
 *  A used-up invite is inactive but not over: the drones that used it may join
 *  again with it until then. */
export function inviteSecondsLeft(invite: FleetInvite, nodeMs: number): number | null {
  if (invite.expires_at === null) return null;
  const left = Math.floor(invite.expires_at - nodeMs / 1000);
  return left > 0 ? left : null;
}

/** A network a new drone can join over now. */
export interface JoinNetwork {
  id: InviteNetwork;
  /** Its Wi-Fi name, null when the node has not said it. */
  ssid: string | null;
}

/** The networks that take new drones now, the router first. With none the
 *  station decides, and says why it cannot. */
export function joinNetworks(
  fleet: Pick<FleetMembers, "router" | "hotspots"> | undefined,
  hotspotSsid: string | null,
): JoinNetwork[] {
  const ready: JoinNetwork[] = [];
  if (fleet?.router && fleet.router.problem === null) ready.push({ id: "router", ssid: fleet.router.ssid });
  if (fleet?.hotspots.some((h) => h.up)) ready.push({ id: "hotspot", ssid: hotspotSsid });
  return ready;
}

/** Everything the station receives of a drone's video, null when neither
 *  stream could be measured. */
export function videoKbps({ video }: Pick<FleetMember, "video">): number | null {
  if (video.grid_kbps === null && video.main_kbps === null) return null;
  return (video.grid_kbps ?? 0) + (video.main_kbps ?? 0);
}

/** A picture older than this has visibly stopped. */
const FROZEN_MS = 2_000;

/** The age of the last frame in seconds when the picture has stopped. */
export function frozenSeconds({ video }: Pick<FleetMember, "video">): number | null {
  const age = video.last_frame_age_ms;
  return age !== null && age > FROZEN_MS ? Math.floor(age / 1000) : null;
}

export function signalTone(dbm: number | null): Tone | undefined {
  if (dbm === null || dbm > -70) return undefined;
  return dbm > -80 ? "warn" : "err";
}

/** The retry share past which the station lowers a drone's video. */
const RETRY_HIGH_PCT = 30;

export function retryTone(pct: number | null): Tone | undefined {
  return pct !== null && pct > RETRY_HIGH_PCT ? "warn" : undefined;
}
