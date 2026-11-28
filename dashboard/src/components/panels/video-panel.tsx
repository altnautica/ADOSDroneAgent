import { Image as ImageIcon, Video, VideoOff } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { useSnapshot } from "@/hooks/use-snapshot";
import { useStatus } from "@/hooks/use-status";
import { useWfb } from "@/hooks/use-wfb";
import { fmtBitrate, fmtNum } from "@ados/web-shared/format.ts";
import { capturedLabel, fetchSnapshot } from "@ados/web-shared/api/snapshot.ts";
import { cn } from "@/lib/utils";
import { wfbStateLabel } from "@ados/web-shared/state-labels.ts";
import { cameraVideoUrls, videoIdleDetailKey } from "@/lib/video-page";
import { VideoDetections } from "@/components/panels/video-detections";
import { CameraSelect, GimbalBadge, LayerToggles, VideoLayers } from "@/components/panels/video-layers";
import { useResource } from "@/hooks/use-resource";
import { cameraOptions, DEFAULT_CAMERA_ID, defaultLeasedLayers } from "@/lib/video-layer-lease";
import { PANEL_HERO_HOLD, panelWantsHero } from "@/lib/video-hero-hold";
import { useHeroHold } from "@ados/web-shared/hero-hold.ts";
import { useProfile } from "@ados/web-shared/use-profile.ts";
import { useVideoTransport } from "@ados/web-shared/use-video-transport.ts";
import type { TransportKind } from "@ados/web-shared/video-transport.ts";
import { useWakeLock } from "@ados/web-shared/wake-lock.ts";

// Playback goes through the shared video transport: it reports `live` only
// once a frame is presented, re-dials a frozen feed once and steps to the next
// transport on a second freeze or a failure. The order is profile-driven and
// overridable from the UI:
//
//   ground_station → HLS first (~3-5 s latency, no decoder freeze)
//   drone           → WHEP first (~100-300 ms latency, local camera)
//
// HLS-first on ground is a deliberate trade-off: the WFB-rx → MediaMTX path
// can drop WHEP into a browser decoder-sync freeze after a few seconds in the
// field. When every transport fails, the panel shows a still snapshot from
// the agent while the transport keeps retrying.
type Transport = TransportKind;

/** True while the element is at least partly on screen. */
function useOnScreen(ref: React.RefObject<HTMLElement | null>): boolean {
  const [visible, setVisible] = useState(true);
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof IntersectionObserver === "undefined") return;
    const io = new IntersectionObserver((entries) => {
      setVisible(entries.some((e) => e.isIntersecting));
    });
    io.observe(el);
    return () => io.disconnect();
  }, [ref]);
  return visible;
}

export function VideoPanel() {
  const { t } = useTranslation();
  const status = useStatus();
  const snap = useSnapshot();
  const wfb = useWfb();
  const profile = useProfile();

  const panelRef = useRef<HTMLDivElement | null>(null);
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const [retryToken, setRetryToken] = useState(0);
  const [layerToggles, setLayerToggles] = useState(defaultLeasedLayers);
  // One camera choice drives both the detection boxes and the layers.
  const [cameraId, setCameraId] = useState(DEFAULT_CAMERA_ID);
  const roster = useResource<{ cameras?: { id?: unknown }[] }>("video-roster", "/api/video/roster", 30_000);
  const cameras = useMemo(() => cameraOptions(roster.data), [roster.data]);
  // Object URL of a still frame grabbed from the live stream, fetched with the
  // credential when every live transport failed, and when the agent took it.
  const [snapshotUrl, setSnapshotUrl] = useState<string | null>(null);
  const [snapshotAt, setSnapshotAt] = useState<Date | null>(null);
  const [snapshotError, setSnapshotError] = useState(false);

  // The transport follows the camera choice, so the detections and layers
  // drawn over the picture belong to the camera shown.
  const { whepUrl, hlsUrl } = cameraVideoUrls(
    { whepUrl: status.data?.video?.whep_url ?? "", hlsUrl: status.data?.video?.hls_url ?? "" },
    cameraId,
  );
  const v = snap.data?.video;
  const codec = v?.codec ?? "";
  const w = v?.width ?? 0;
  const h = v?.height ?? 0;
  const fps = v?.fps ?? 0;
  const bitrate = v?.bitrate_kbps ?? 0;
  const pipelineState = v?.state ?? "unknown";
  const g2g = v?.glass_to_glass_ms;

  const isGround = profile === "ground_station";

  // Profile-driven default; the operator can override it with the Transport
  // chip for the life of the page.
  const defaultTransport: Transport = isGround ? "hls" : "whep";
  const [override, setOverride] = useState<Transport | null>(null);
  const preferredTransport = override ?? defaultTransport;

  const wfbPacketsReceived = wfb.data?.packets_received ?? 0;
  const wfbState = wfb.data?.state ?? "unknown";
  const wfbChannel = wfb.data?.actual_channel ?? null;
  const wfbStreaming = wfbPacketsReceived > 0;
  const waitingForWfb = isGround && !wfbStreaming;
  const wfbWaitDetail = wfbChannel
    ? t("video.panel.wfbWaitDetailChannel", { state: wfbStateLabel(wfbState), channel: wfbChannel })
    : t("video.panel.wfbWaitDetail", { state: wfbStateLabel(wfbState) });

  const pipelineRunning = pipelineState === "running";
  const haveAnyUrl = whepUrl.length > 0 || hlsUrl.length > 0;

  // The order of attempts, dropping any leg whose URL is empty.
  const order = useMemo(() => {
    const legs: Transport[] =
      preferredTransport === "hls" ? ["hls", "whep"] : ["whep", "hls"];
    return legs.filter((leg) => (leg === "hls" ? hlsUrl : whepUrl).length > 0);
  }, [preferredTransport, whepUrl, hlsUrl]);

  const onScreen = useOnScreen(panelRef);
  const canStream = pipelineRunning && order.length > 0 && profile !== null;
  const playing = canStream && onScreen;

  const feed = useVideoTransport(videoRef, {
    order,
    whepUrl,
    hlsUrl,
    reconnectKey: `${retryToken}:${cameraId}`,
    enabled: playing,
  });
  // The screen stays awake only while a feed is being shown.
  useWakeLock(playing);
  // The drone streams full rate while this panel can show it and the page is
  // visible; scrolling it out of view keeps the hold, so the encoder is not
  // restarted on every scroll.
  useHeroHold(PANEL_HERO_HOLD, panelWantsHero(canStream, profile));

  const state: "idle" | "connecting" | "live" | "frozen" | "failed" = playing
    ? feed.state
    : "idle";
  // `/api/video/snapshot` is the primary camera's frame, so another camera
  // shows no still rather than the wrong picture.
  const showSnapshot = state === "failed" && cameraId === DEFAULT_CAMERA_ID;

  // The still-frame fallback. Fetched (not an <img src>) so it carries the
  // dashboard's credential.
  useEffect(() => {
    if (!showSnapshot) return;
    const ac = new AbortController();
    let url: string | null = null;
    setSnapshotError(false);
    fetchSnapshot(ac.signal).then(
      (shot) => {
        url = URL.createObjectURL(shot.blob);
        setSnapshotUrl(url);
        setSnapshotAt(shot.capturedAt);
      },
      () => {
        if (!ac.signal.aborted) setSnapshotError(true);
      },
    );
    return () => {
      ac.abort();
      if (url) URL.revokeObjectURL(url);
      setSnapshotUrl(null);
      setSnapshotAt(null);
    };
  }, [showSnapshot, retryToken, cameraId]);

  const isLive = state === "live";
  const transportLabel = feed.transport === "hls" ? "hls" : "webrtc";
  const badgeText =
    state === "live"
      ? t("video.panel.badgeLive", { transport: transportLabel })
      : state === "frozen"
        ? t("video.panel.badgeFrozen", { transport: transportLabel })
        : state === "connecting"
          ? t("video.panel.badgeConnecting")
          : state === "failed"
            ? snapshotUrl
              ? t("video.panel.badgeSnapshot")
              : t("video.panel.badgeError")
            : t("video.panel.badgeIdle");
  const badgeClass =
    state === "live"
      ? feed.transport === "hls"
        ? "border-warn/40 text-warn"
        : "border-ok/40 text-ok"
      : state === "frozen" || state === "failed"
        ? "border-destructive/40 text-destructive"
        : "border-muted-foreground/40 text-muted-foreground";
  const badgeTitle =
    state === "live" && feed.highLatency
      ? t("video.panel.titleFellBack")
      : state === "live" && feed.transport === "hls"
        ? t("video.panel.titleHls")
        : state === "frozen"
          ? t("video.panel.titleFrozen")
          : undefined;

  return (
    <Card ref={panelRef}>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Video className={cn("h-3.5 w-3.5", isLive && "text-ok")} aria-hidden />
          {t("video.panel.title")}
          <span
            className={cn(
              "ml-auto text-xs uppercase tracking-wider px-1.5 py-0.5 rounded border",
              badgeClass,
            )}
            title={badgeTitle}
          >
            {badgeText}
            {state === "live" && feed.highLatency ? t("video.panel.highLatencySuffix") : ""}
          </span>
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        {whepUrl && hlsUrl && (
          <TransportChip
            value={preferredTransport}
            onChange={setOverride}
            isGround={isGround}
          />
        )}

        {!isGround && (
          <div className="flex flex-wrap items-center justify-between gap-2">
            <LayerToggles
              toggles={layerToggles}
              onChange={(id, on) => setLayerToggles((s) => ({ ...s, [id]: on }))}
            />
            <CameraSelect options={cameras} value={cameraId} onChange={setCameraId} label={t("nav.camera")} />
            <GimbalBadge />
          </div>
        )}

        <div className="relative aspect-video w-full rounded-md border border-border bg-letterbox overflow-hidden">
          <video
            ref={videoRef}
            className="absolute inset-0 h-full w-full object-contain"
            muted
            autoPlay
            playsInline
          />
          {!isGround && <VideoLayers active={state === "live"} videoRef={videoRef} toggles={layerToggles} cameraId={cameraId} />}
          {!isGround && <VideoDetections active={state === "live"} videoRef={videoRef} cameraId={cameraId} />}
          {showSnapshot && snapshotUrl && (
            <img
              src={snapshotUrl}
              alt={t("video.panel.lastSnapshot")}
              className="absolute inset-0 h-full w-full object-contain"
            />
          )}
          {state !== "live" && state !== "frozen" && (
            <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-scrim text-xs text-white/70">
              {state === "idle" && (
                <>
                  <VideoOff className="h-6 w-6 opacity-60" aria-hidden />
                  <div>
                    {waitingForWfb
                      ? t("video.panel.waitingForWfb")
                      : pipelineState === "no_camera"
                        ? t("video.panel.noCamera")
                        : !haveAnyUrl
                          ? t("video.panel.noStream")
                          : canStream && !onScreen
                            ? t("video.panel.pausedOffScreen")
                            : t("video.panel.pipelineIdle")}
                  </div>
                  <div className="text-xs max-w-xs text-center">
                    {waitingForWfb
                      ? wfbWaitDetail
                      : t(videoIdleDetailKey(isGround))}
                  </div>
                </>
              )}
              {state === "connecting" && (
                <div className="text-center">
                  {waitingForWfb ? (
                    <>
                      {t("video.panel.waitingForWfb")}
                      <div className="text-xs mt-1 opacity-80">
                        {wfbWaitDetail}
                      </div>
                    </>
                  ) : (
                    <>{t("video.panel.connectingEllipsis")}</>
                  )}
                </div>
              )}
              {state === "failed" && snapshotUrl && (
                <div className="absolute bottom-2 left-2 right-2 flex items-center justify-between gap-2 bg-background/80 rounded px-2 py-1">
                  <div className="flex items-center gap-1 text-xs">
                    <ImageIcon className="h-3 w-3" aria-hidden />
                    {t("video.panel.snapshotOnly")}
                    {snapshotAt && (
                      <span className="font-mono opacity-80">
                        · {capturedLabel(snapshotAt)}
                      </span>
                    )}
                  </div>
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => setRetryToken((n) => n + 1)}
                  >
                    {t("common.retry")}
                  </Button>
                </div>
              )}
              {state === "failed" && !snapshotUrl && (
                <>
                  <VideoOff className="h-6 w-6 opacity-60" aria-hidden />
                  <div className="text-destructive max-w-md text-center">
                    {waitingForWfb
                      ? t("video.panel.noVideoWfb", { detail: wfbWaitDetail })
                      : snapshotError
                        ? t("video.panel.snapshotAlsoUnavailable", {
                            error: feed.error ?? t("video.panel.streamUnavailable"),
                          })
                        : feed.error || t("video.panel.streamUnavailable")}
                  </div>
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => setRetryToken((n) => n + 1)}
                  >
                    {t("common.retry")}
                  </Button>
                </>
              )}
            </div>
          )}
        </div>

        <div className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-sm">
          <div className="text-xs text-muted-foreground">{t("video.fields.pipeline")}</div>
          <div className="font-mono">{pipelineState}</div>

          {codec && (
            <>
              <div className="text-xs text-muted-foreground">{t("video.fields.codec")}</div>
              <div className="font-mono">{codec}</div>
            </>
          )}

          {w > 0 && h > 0 && (
            <>
              <div className="text-xs text-muted-foreground">{t("video.fields.res")}</div>
              <div className="font-mono">{`${w}×${h}`}</div>
            </>
          )}

          {fps > 0 && (
            <>
              <div className="text-xs text-muted-foreground">{t("video.fields.fps")}</div>
              <div className="font-mono">{fmtNum(fps, 0)}</div>
            </>
          )}

          {bitrate > 0 && (
            <>
              <div className="text-xs text-muted-foreground">{t("video.fields.bitrate")}</div>
              <div className="font-mono">{fmtBitrate(bitrate)}</div>
            </>
          )}

          {g2g != null && (
            <>
              <div className="text-xs text-muted-foreground">{t("video.fields.g2g")}</div>
              <div className="font-mono">{`${fmtNum(g2g, 0)} ms`}</div>
            </>
          )}
        </div>
      </CardContent>
    </Card>
  );
}

function TransportChip({
  value,
  onChange,
  isGround,
}: {
  value: Transport;
  onChange: (next: Transport) => void;
  isGround: boolean;
}) {
  const { t } = useTranslation();
  const hint = isGround
    ? t("video.transport.hintGround")
    : t("video.transport.hintDrone");
  return (
    <div
      className="inline-flex items-center gap-1 text-xs uppercase tracking-wider"
      title={hint}
    >
      <span className="text-muted-foreground">{t("video.transport.label")}</span>
      <div className="inline-flex rounded border border-border overflow-hidden">
        <button
          type="button"
          onClick={() => onChange("hls")}
          className={cn(
            "px-2 py-0.5 transition-colors",
            value === "hls"
              ? "bg-accent text-accent-foreground"
              : "bg-transparent text-muted-foreground hover:bg-accent/40",
          )}
        >
          {t("video.transport.hls")}
        </button>
        <button
          type="button"
          onClick={() => onChange("whep")}
          className={cn(
            "px-2 py-0.5 transition-colors border-l border-border",
            value === "whep"
              ? "bg-accent text-accent-foreground"
              : "bg-transparent text-muted-foreground hover:bg-accent/40",
          )}
        >
          {t("video.transport.webrtc")}
        </button>
      </div>
    </div>
  );
}
