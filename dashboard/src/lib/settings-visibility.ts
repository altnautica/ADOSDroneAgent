import { gateDecision, type HostKind } from "@/lib/node-identity";
import { ROUTES } from "@/route-table";
import type { Profile } from "@ados/web-shared/api/types.ts";

/** Whether a settings page shows in the menu of a node of `profile` on `host`,
 *  by the same table and rule as the page's own gate, so the menu never offers
 *  a page whose writes would do nothing. Every page stays listed until the
 *  agent names its profile, and on a profile the dashboard does not know. */
export function settingsPageVisible(path: string, profile: Profile, host: HostKind): boolean {
  if (profile === "unknown") return true;
  const route = ROUTES.find((r) => r.path === path);
  if (!route) return false;
  return gateDecision(profile, "direct", route.profiles ?? [], undefined, route.hosts ?? undefined, host) === "pass";
}
