// Holds the operator link to the pilot for the shell's lifetime, whichever
// screen is up: its heartbeat is what the pilot's link-loss failsafe watches,
// so opening Settings in flight must not end it. Only a node that flies opens
// it, and never in demo mode. The stick stream is the Feed's own
// (`use-pilot-input`) and stops when the Feed goes away.
//
// On a ground station the link is to the drone selected there. Another
// selection is another link: the sticks are released on the drone flown until
// now, and nothing of its state is shown as the next one's. A read that fails
// changes nothing, so an agent that restarts does not take the drone away.

import { useEffect } from "react";

import { isKiosk } from "@/lib/kiosk";
import { connectPilotLink, pilotLinkSource } from "@/lib/pilot-link";
import { isDemoMode } from "@/lib/utils";
import { PILOT_TARGET_PATH, takePilotTarget, usePilotTargetStore } from "@/stores/pilot-target-store";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { pollLoop } from "@ados/web-shared/poll-loop.ts";
import type { AgentProfile } from "@ados/web-shared/use-profile.ts";

/** How often a ground station's selection is read. */
const TARGET_POLL_MS = 1000;

export function usePilotLink(profile: AgentProfile | null): void {
  const groundStation = profile === "ground_station";
  const flies = groundStation || profile === "drone";
  const answered = usePilotTargetStore((s) => s.groundStation);
  const block = usePilotTargetStore((s) => s.block);
  const deviceId = usePilotTargetStore((s) => s.deviceId);

  useEffect(() => {
    if (!groundStation || isDemoMode()) return;
    // The link outlives a hidden page, so the selection is read there too.
    return pollLoop(
      async (signal) => takePilotTarget(await apiFetch<unknown>(PILOT_TARGET_PATH, { signal })),
      () => TARGET_POLL_MS,
      { pauseWhenHidden: false },
    );
  }, [groundStation]);

  useEffect(() => {
    if (groundStation && !answered) return;
    const source = pilotLinkSource({ flies, groundStation, kiosk: isKiosk(), demo: isDemoMode() });
    return source ? connectPilotLink(source, { deviceId, block }) : undefined;
  }, [flies, groundStation, answered, deviceId, block]);
}
