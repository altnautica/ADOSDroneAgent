// Stream quality: how this window holds the drone on the `main` video tier
// (`/api/video/tier`). A radio drone boots on `low` (640x360 at 10 fps) until
// something asks for more:
// - on every quality, Auto included, the Feed holds a `main` lease for as long
//   as it is mounted and the page is visible (`useFeedMainTierHold`, holder
//   `<lease owner>.feed`), released a few seconds after the Feed goes away;
// - High also pins a lease under the window's own lease owner for the life of
//   the page, so the drone stays on `main` while this window shows another
//   screen. It is what `streamQualityOf` reads back: High while the node lists
//   that pinned lease.
// Both are shared tier holds (`@ados/web-shared/main-tier-hold`): renewed at a third of the
// lease, a failed renewal retried within seconds. A ground station has no
// tier route, so the Feed takes no hold there (nor before the profile is
// known); it keeps its selected drone in focus instead (`hooks/use-fleet`). Demo mode takes neither.

import { create } from "zustand";

import { LEASE_OWNER } from "@/lib/lease-owner";
import { isDemoMode } from "@/lib/utils";
import { ApiError, apiFetch, errorDetail } from "@ados/web-shared/api-fetch.ts";
import { toast } from "@ados/web-shared/api/toast.ts";
import { createMainTierHold, useMainTierHold, VIDEO_TIER_PATH, type VideoTierState } from "@ados/web-shared/main-tier-hold.ts";
import { useProfile } from "@ados/web-shared/use-profile.ts";

export const STREAM_QUALITIES = ["auto", "high"] as const;
export type StreamQuality = (typeof STREAM_QUALITIES)[number];

/** The Feed's own holder: distinct from the pinned lease, so leaving the Feed
 *  never drops a High choice. */
export const FEED_HOLDER = `${LEASE_OWNER}.feed`;

const feedHold = createMainTierHold(FEED_HOLDER);
const pinHold = createMainTierHold(LEASE_OWNER, { graceMs: 0 });
let releasePin: (() => void) | null = null;

/** The Feed holds the drone on `main` while it is mounted and shown, on any
 *  node but a ground station. */
export function useFeedMainTierHold(): void {
  const profile = useProfile();
  useMainTierHold(feedHold, !isDemoMode() && profile !== null && profile !== "ground_station");
}

/** The quality this window has chosen, read from the tier state: High
 *  while the node lists its pinned lease. */
export function streamQualityOf(state: VideoTierState, holder: string): StreamQuality {
  return state.leases?.some((l) => l.holder === holder) ? "high" : "auto";
}

function unpin() {
  releasePin?.();
  releasePin = null;
}

/** The stream quality field's state: null until known, and while the node has
 *  no tier route. */
export const useStreamQualityStore = create<{
  quality: StreamQuality | null;
  load: () => Promise<void>;
  set: (q: StreamQuality) => Promise<void>;
}>((set, get) => ({
  quality: null,
  load: async () => {
    if (isDemoMode()) {
      set({ quality: "auto" });
      return;
    }
    let state: VideoTierState;
    try {
      state = await apiFetch<VideoTierState>(VIDEO_TIER_PATH);
    } catch {
      set({ quality: null });
      return;
    }
    // The node lists this window's pinned lease: keep it renewed, unless Auto
    // was chosen since (a release that has not landed yet).
    if (streamQualityOf(state, LEASE_OWNER) === "high" && !releasePin && get().quality !== "auto") releasePin = pinHold.acquire();
    set({ quality: releasePin ? "high" : "auto" });
  },
  set: async (q) => {
    if (isDemoMode()) {
      set({ quality: q });
      return;
    }
    if (q === "auto") {
      unpin();
      set({ quality: "auto" });
      return;
    }
    releasePin ??= pinHold.acquire();
    try {
      const quality = streamQualityOf((await pinHold.answer()) ?? {}, LEASE_OWNER);
      if (quality === "auto") unpin();
      set({ quality });
    } catch (e) {
      unpin();
      toast.err(e instanceof ApiError ? errorDetail(e.body, e.message) : String(e));
    }
  },
}));
