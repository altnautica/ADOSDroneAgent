// L0 — the full-bleed video layer. Plays the active leg through the shared
// video transport (WHEP first, HLS as the fallback, a frame watchdog deciding
// what "live" and "frozen" mean) and mirrors its snapshot into the feed store
// so the status strip and alerts read the real element, never a guess. While
// no picture plays, a note says why, below the centre marks (never under the
// reticle or the horizon mark), in the spec's words and never an exception's
// text. With `?debug=video` the main video also shows its receive rates.

import { useEffect, useRef, useState } from "react";

import { VideoStatsReadout } from "@/components/feed/video-stats-readout";
import { linkHasNoRf, VIDEO_NOTE_TOP, videoNote } from "@/lib/flight-layout";
import { useChromeScale } from "@/lib/ui-scale";
import { isVideoDebug } from "@/lib/utils";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { useVideoTransport } from "@ados/web-shared/use-video-transport.ts";
import { useProfile } from "@ados/web-shared/use-profile.ts";
import type { VideoStats } from "@ados/web-shared/video-stats.ts";
import type { VideoTransportSnapshot } from "@ados/web-shared/video-transport.ts";
import { useFeedStore } from "@/stores/feed-store";
import { useStatusStore } from "@/stores/status-store";

const ORDER: ("whep" | "hls")[] = ["whep", "hls"];

export function VideoLayer({
  whepUrl,
  hlsUrl,
  reconnectKey,
  hasSource = true,
  enabled = true,
  onSnapshot,
}: {
  /** WHEP endpoint for the active leg (`/whep`, or `/whep?camera=<id>`). */
  whepUrl: string;
  /** HLS endpoint for the same leg. */
  hlsUrl: string;
  /** Changing this tears the session down and dials again. */
  reconnectKey?: string;
  /** False when the agent reports no video source (`videoHasSource`): the
   *  note says so rather than dialling an endpoint that cannot answer. */
  hasSource?: boolean;
  /** False keeps the transport idle (the video is nowhere on screen). */
  enabled?: boolean;
  /** A secondary instance (the picture-in-picture inset) receives its
   *  snapshot here instead, so it never overwrites the main video's state in
   *  the feed store. */
  onSnapshot?: (snapshot: VideoTransportSnapshot) => void;
}) {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  // A press on the note's Retry dials again.
  const [retries, setRetries] = useState(0);
  const [stats, setStats] = useState<VideoStats | null>(null);
  const ownsStore = onSnapshot === undefined;
  const showStats = ownsStore && isVideoDebug();
  const snapshot = useVideoTransport(videoRef, {
    order: ORDER,
    whepUrl,
    hlsUrl,
    reconnectKey: `${reconnectKey ?? ""}#${retries}`,
    enabled,
    onStats: showStats ? setStats : undefined,
  });
  const setVideo = useFeedStore((s) => s.setVideo);

  useEffect(() => {
    if (onSnapshot) onSnapshot(snapshot);
    else setVideo(snapshot);
  }, [snapshot, setVideo, onSnapshot]);
  useEffect(() => (ownsStore ? () => setVideo(null) : undefined), [ownsStore, setVideo]);

  const k = useChromeScale();

  // A ground station whose radio hears nothing from the drone gets no video:
  // say so rather than "Connecting to video…" for ever.
  const isGround = useProfile() === "ground_station";
  const linkDiag = useStatusStore((s) => s.status?.link?.link_diag ?? null);
  const noRf = isGround && linkHasNoRf(linkDiag);
  const note = videoNote(snapshot.state, hasSource && (whepUrl !== "" || hlsUrl !== ""), noRf);

  return (
    <div className="absolute inset-0 z-0 bg-letterbox">
      <video
        ref={videoRef}
        className="h-full w-full object-contain"
        autoPlay
        muted
        playsInline
      />
      {note ? (
        // The inset has no centre marks: its note stays centred.
        <div
          className={ownsStore ? "absolute inset-x-0 flex justify-center" : "absolute inset-0 flex items-center justify-center"}
          style={ownsStore ? { top: `var(--video-note-top, ${VIDEO_NOTE_TOP})` } : undefined}
          data-testid="video-note"
        >
          <span
            className="pointer-events-auto flex items-center rounded-md bg-hud-glass-strong text-hud-ink-2"
            style={{ fontSize: `${14 * k}px`, lineHeight: `${18 * k}px`, padding: `${8 * k}px ${14 * k}px`, gap: `${10 * k}px` }}
          >
            {note.text}
            {note.retry ? (
              <button
                type="button"
                onClick={() => setRetries((n) => n + 1)}
                className="rounded-md border border-hud-hair font-semibold text-hud-ink"
                style={{ minHeight: 48, padding: `0 ${12 * k}px` }}
                data-testid="video-retry"
              >
                {specText("video.state.retry")}
              </button>
            ) : null}
          </span>
        </div>
      ) : null}
      {showStats ? <VideoStatsReadout stats={stats} /> : null}
    </div>
  );
}
