// What a ground station's cockpit reads of its fleet: the drones, for the picker
// and the Feed, and the selected drone's video while the Feed shows it.

import { useEffect, useState } from "react";

import { usePageVisible } from "@/hooks/use-page-visible";
import { fleetPicture, FOCUS_RENEW_MS, FOCUS_TTL_S } from "@/lib/fleet-picture";
import { FEED_HOLDER } from "@/lib/stream-quality";
import { isDemoMode } from "@/lib/utils";
import { selectedMember, useFleetStore } from "@/stores/fleet-store";
import { focusFleetDrone, getFleetMembers, releaseFleetFocus } from "@ados/web-shared/api/fleet-links.ts";
import { pollLoop } from "@ados/web-shared/poll-loop.ts";

const FLEET_POLL_MS = 1000;

/** Keep the fleet store current while `enabled`. A read that fails keeps the
 *  last answer. */
export function useFleetPoll(enabled: boolean): void {
  useEffect(() => {
    if (!enabled || isDemoMode()) return;
    return pollLoop(
      async (signal) => useFleetStore.setState({ fleet: await getFleetMembers(signal) }),
      () => FLEET_POLL_MS,
    );
  }, [enabled]);
}

/**
 * The media path of the selected drone's picture, or null where the station's
 * own `main` is the one to play: on a drone, with no drone selected, and before
 * the fleet was read. The drone is kept in focus while the Feed shows it, so the
 * operator who flies it sees full quality; a station with no room for that says
 * so and the smaller picture plays.
 */
export function useSelectedPicture(groundStation: boolean): string | null {
  const member = useFleetStore((s) => (groundStation ? selectedMember(s.fleet) : null));
  const deviceId = member?.device_id ?? null;
  const visible = usePageVisible();
  const [focused, setFocused] = useState<string | null>(null);

  useEffect(() => {
    if (!deviceId || !visible || isDemoMode()) return;
    const stop = pollLoop(
      async (signal) => {
        const answer = await focusFleetDrone(deviceId, FEED_HOLDER, FOCUS_TTL_S, signal);
        setFocused(answer.granted ? deviceId : null);
      },
      () => FOCUS_RENEW_MS,
    );
    return () => {
      stop();
      setFocused(null);
      // A release that does not arrive lapses with the lease.
      releaseFleetFocus(deviceId, FEED_HOLDER).catch(() => undefined);
    };
  }, [deviceId, visible]);

  return fleetPicture(member, focused);
}
