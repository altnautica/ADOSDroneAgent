// The fleet router: an ordinary Wi-Fi router the drones join, with the ground
// station on it by cable. The passphrase is only ever sent, never read back.

import type { FleetRouterUpdate, FleetRouterView } from "../agent-api.generated";
import { apiFetch, SLOW_TIMEOUT_MS } from "../api-fetch";

const PATH = "/api/v1/ground-station/network/fleet-router";

export function getFleetRouter(signal?: AbortSignal): Promise<FleetRouterView> {
  return apiFetch<FleetRouterView>(PATH, { signal });
}

/** Change what `update` names; the answer is the router after it. */
export function putFleetRouter(update: FleetRouterUpdate): Promise<FleetRouterView> {
  return apiFetch<FleetRouterView>(PATH, { method: "PUT", timeoutMs: SLOW_TIMEOUT_MS, body: update });
}
