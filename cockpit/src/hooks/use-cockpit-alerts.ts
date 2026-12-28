// The cockpit's active alerts (`lib/alerts` rules) from the live stores, aged
// by one 1 Hz tick so the link timers advance between telemetry frames.

import { useNow } from "@/hooks/use-now";
import { computeAlerts, type CockpitAlert } from "@/lib/alerts";
import { FOLLOW_STOPPED_SHOW_MS } from "@ados/web-shared/hud/follow-words.ts";
import { useFeedStore } from "@/stores/feed-store";
import { useFlightStore } from "@/stores/flight-store";
import { useNavStreamStore } from "@/stores/nav-stream-store";
import { usePilotTargetStore } from "@/stores/pilot-target-store";
import { useStatusStore } from "@/stores/status-store";

export function useCockpitAlerts(): CockpitAlert[] {
  const status = useStatusStore((s) => s.status);
  const battery = useStatusStore((s) => s.battery);
  const telemetry = useFlightStore((s) => s.telemetry);
  const live = useFlightStore((s) => s.live);
  const video = useFeedStore((s) => (s.videoMounted ? s.video.state : null));
  const lastLiveAt = useFlightStore((s) => s.lastLiveAt);
  const armedAtLastLive = useFlightStore((s) => s.armedAtLastLive);
  const targetBlock = usePilotTargetStore((s) => s.block);
  const now = useNow(1000, "monotonic");
  const event = useNavStreamStore((s) => s.event);
  const wall = useNow(event ? 1000 : null);
  const followStopped =
    event?.data.topic === "follow.stopped" && wall - event.at <= FOLLOW_STOPPED_SHOW_MS ? event.data.reason : null;

  return computeAlerts({
    status,
    telemetry,
    battery,
    msSinceLive: live ? 0 : lastLiveAt === null ? null : Math.max(0, now - lastLiveAt),
    video,
    armedAtLastLive,
    followStopped,
    targetBlock,
  });
}
