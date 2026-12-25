// The target to show as designated: the one a fresh `follow.state` reports,
// whichever screen or operator picked it, else the one this cockpit
// designated. A reload or a second screen so shows who is being followed.

import { useNow } from "@/hooks/use-now";
import { FOLLOW_FRESH_MS, type DesignatedRef } from "@ados/web-shared/hud/target-state.ts";
import { followedTrack } from "@ados/web-shared/hud/target-pick.ts";
import { useNavStreamStore } from "@/stores/nav-stream-store";

const NO_BOX = { x: 0, y: 0, width: 0, height: 0 };

/** `mainCameraId` stands in when the follow names no camera. */
export function useShownDesignation(mainCameraId: string | null): DesignatedRef | null {
  const designated = useNavStreamStore((s) => s.designated);
  const follow = useNavStreamStore((s) => s.follow);
  const now = useNow(follow ? 1000 : null);
  const fresh = follow && now - follow.at <= FOLLOW_FRESH_MS ? follow.data : null;
  const followed = followedTrack(fresh, designated?.cameraId ?? mainCameraId);
  if (!followed) return designated;
  if (designated?.trackId === followed.trackId && designated.cameraId === followed.cameraId) return designated;
  return { ...followed, bbox: NO_BOX };
}
