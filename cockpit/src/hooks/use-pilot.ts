// The pilot state (the `pilot` nav kind, from the nav stream or the pilot
// link) and the flight-state chip derived from it. A cockpit on a node with no
// pilot running reads null and every pilot surface shows its absent state.

import { useEffect, useState } from "react";

import { useActiveSkillDetail } from "@/hooks/use-follow-skill";
import { useNow } from "@/hooks/use-now";
import { usePageVisible } from "@/hooks/use-page-visible";
import { layerFrames } from "@/lib/layer-frames";
import { setChipEtaLease } from "@/lib/nav-stream";
import { PILOT_SESSION } from "@/lib/pilot-link";
import { chipInputs, freshLocalPos } from "@ados/web-shared/hud/chip-inputs.ts";
import type { ArFrame, PilotState } from "@ados/web-shared/hud/cockpit-frames.ts";
import { flightStateChip, type ChipView } from "@ados/web-shared/hud/flight-state.ts";
import { pilotFresh } from "@ados/web-shared/hud/pilot-fresh.ts";
import { useFlightStore } from "@/stores/flight-store";
import { useNavStreamStore, type Stamped } from "@/stores/nav-stream-store";

export function usePilot(): Stamped<PilotState> | null {
  return useNavStreamStore((s) => s.pilot);
}

/** The pilot state while it is fresh (shared `pilotFresh`), else null,
 *  re-evaluated twice a second so a stalled pilot ages out with no new frame
 *  to re-render it. */
export function useFreshPilot(): PilotState | null {
  const pilot = usePilot();
  const now = useNow(pilot ? 500 : null);
  return pilot !== null && pilotFresh(pilot.at, now) ? pilot.data : null;
}

/** Whether the stick session belongs to another surface. */
export function sticksElsewhere(p: PilotState | null): { label: string } | null {
  const s = p?.inputSession;
  if (!s) return null;
  if (s.session === null || s.session === PILOT_SESSION) return null;
  return { label: s.label || s.src };
}

/** The newest `ar` frame and its age. The age is read on the monotonic clock
 *  the layer store stamps frames with, so a wall-clock step (a ground station
 *  setting its clock after boot) cannot hide or freeze the ETA. */
export function currentArFrame(): { arFrame: ArFrame | null; arAgeMs: number } {
  return { arFrame: layerFrames.ar.data, arAgeMs: performance.now() - layerFrames.ar.seen };
}

/** The chip for the current pilot state, re-evaluated twice a second so it
 *  dims when the state goes stale. Null with no pilot state at all.
 *
 *  The mission ETA comes from the `ar` frame, which the agent computes only
 *  for a leased camera, so while a mission runs (or is paused) and the page
 *  shows, the chip holds its own `ar_route` lease: the ETA stays when the
 *  video is lost or the map view takes the screen. */
export function useFlightChip(): ChipView | null {
  const pilot = usePilot();
  const now = useNow(500);
  const homeDistM = useFlightStore((s) => s.telemetry?.home_distance ?? null);
  const localPos = useFlightStore((s) => s.telemetry?.local_position ?? null);
  const skillDetail = useActiveSkillDetail();
  const [completeAt, setCompleteAt] = useState<number | null>(null);
  const missionState = pilot?.data.mission?.state ?? null;
  const complete = missionState === "complete";
  const wantsEta = usePageVisible() && (missionState === "active" || missionState === "paused");
  useEffect(() => {
    if (!wantsEta) return;
    setChipEtaLease(true);
    return () => setChipEtaLease(false);
  }, [wantsEta]);
  // When the mission turned complete, adjusted while rendering.
  if (complete !== (completeAt !== null)) setCompleteAt(complete ? now : null);
  if (!pilot) return null;
  return flightStateChip(
    chipInputs(pilot.data, now, pilot.at, {
      homeDistM,
      localPos: freshLocalPos(localPos),
      modeDetail: skillDetail,
      completeAgeMs: completeAt === null ? null : now - completeAt,
      // The bottom row shows the horizontal and vertical speed.
      speed: null,
      ...currentArFrame(),
    }),
  );
}
