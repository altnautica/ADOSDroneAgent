// Holds the operator link to the pilot for the shell's lifetime, whichever
// screen is up: its heartbeat is what the pilot's link-loss failsafe watches,
// so opening Settings in flight must not end it. Only a node that flies opens
// it, and never in demo mode. The stick stream is the Feed's own
// (`use-pilot-input`) and stops when the Feed goes away.

import { useEffect } from "react";

import { isKiosk } from "@/lib/kiosk";
import { connectPilotLink, pilotLinkSource } from "@/lib/pilot-link";
import { isDemoMode } from "@/lib/utils";
import type { AgentProfile } from "@ados/web-shared/use-profile.ts";

export function usePilotLink(profile: AgentProfile | null): void {
  const groundStation = profile === "ground_station";
  const flies = groundStation || profile === "drone";
  useEffect(() => {
    const source = pilotLinkSource({ flies, groundStation, kiosk: isKiosk(), demo: isDemoMode() });
    return source ? connectPilotLink(source) : undefined;
  }, [flies, groundStation]);
}
