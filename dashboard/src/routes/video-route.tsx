import { Camera, RefreshCw } from "lucide-react";
import { ReadErrorCard } from "@/components/read-error-card";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { PageShell } from "@/components/page-shell";
import { LinkTuningCard } from "@/components/panels/link-tuning-card";
import { VideoPanel } from "@/components/panels/video-panel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { useResource } from "@/hooks/use-resource";
import { assignmentRows, showsLongRangeRadio } from "@/lib/video-page";
import { fmtBitrate, fmtNum } from "@ados/web-shared/format.ts";
import { capturedLabel, fetchSnapshot } from "@ados/web-shared/api/snapshot.ts";

interface VideoCamerasResponse {
  cameras: Array<{
    device_path: string;
    type: string;
    label: string;
    width: number;
    height: number;
  }>;
  assignments: Record<string, string>;
}

interface VideoConfigResponse {
  radio?: {
    channel?: number;
    band?: string;
    mcs_index?: number;
    fec_k?: number;
    fec_n?: number;
    tx_power_dbm?: number;
    preset?: string;
  };
  encoder?: {
    bitrate_kbps?: number;
    width?: number;
    height?: number;
    fps?: number;
    codec?: string;
  };
  adaptive?: {
    available?: boolean;
    adaptive_bitrate_enabled?: boolean;
  };
  // Set when the agent cannot load config.yaml; radio and encoder are then
  // omitted rather than reported at their defaults.
  configError?: string;
}

interface VideoLatencyResponse {
  latency_ms?: number | null;
  ewma_ms?: number | null;
  samples?: number;
  source?: string;
}

export function VideoRoute() {
  const { t } = useTranslation();
  const { profile } = useNodeIdentity();
  const radioCards = showsLongRangeRadio(profile);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // When the agent grabbed the last downloaded still.
  const [snapshotAt, setSnapshotAt] = useState<Date | null>(null);

  const cameras = useResource<VideoCamerasResponse>(
    "video-cameras",
    "/api/video/cameras",
    15_000,
  );
  const config = useResource<VideoConfigResponse>(
    "video-config",
    "/api/video/config",
    15_000,
  );
  const latency = useResource<VideoLatencyResponse>(
    "video-latency",
    "/api/video/latency",
    3_000,
  );

  const snapshot = async () => {
    setBusy(true);
    setError(null);
    try {
      const shot = await fetchSnapshot();
      setSnapshotAt(shot.capturedAt);
      const url = URL.createObjectURL(shot.blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `ados-snapshot-${(shot.capturedAt ?? new Date()).getTime()}.jpg`;
      a.click();
      URL.revokeObjectURL(url);
    } catch (e) {
      setError(e instanceof Error ? e.message : t("video.route.snapshotFailed"));
    } finally {
      setBusy(false);
    }
  };

  const rescan = async () => {
    setBusy(true);
    setError(null);
    try {
      // Refetch the camera list and config. The list is the agent's latest
      // HAL enumeration, refreshed whenever the video pipeline (re)starts.
      // `refetch()` resolves with the error inside: check the results.
      const results = await Promise.all([cameras.refetch(), config.refetch()]);
      if (results.some((r) => r.isError)) setError(t("video.route.rescanFailed"));
    } catch (e) {
      setError(e instanceof Error ? e.message : t("video.route.rescanFailed"));
    } finally {
      setBusy(false);
    }
  };

  const enc = config.data?.encoder;
  const radio = config.data?.radio;
  const adaptive = config.data?.adaptive;
  const configError = config.data?.configError;
  const fecRatio =
    radio?.fec_k != null && radio?.fec_n != null
      ? `${radio.fec_k} / ${radio.fec_n} (${radio.fec_k > 0 ? Math.round(((radio.fec_n - radio.fec_k) / radio.fec_k) * 100) : 0}%)`
      : "—";
  const camList = cameras.data?.cameras ?? [];
  const assigned = assignmentRows(cameras.data?.assignments);
  const latencyMs = latency.data?.latency_ms;
  const ewma = latency.data?.ewma_ms;
  const samples = latency.data?.samples ?? 0;

  return (
    <PageShell
      title={t("video.panel.title")}
      blurb={t("video.route.blurb")}
      rightAction={
        <div className="flex items-center gap-2">
          {snapshotAt && (
            <span className="text-xs font-mono text-muted-foreground">
              {capturedLabel(snapshotAt)}
            </span>
          )}
          <Button variant="outline" size="sm" onClick={rescan} disabled={busy}>
            <RefreshCw className="h-3.5 w-3.5" /> {t("video.route.rescan")}
          </Button>
          <Button variant="outline" size="sm" onClick={snapshot} disabled={busy}>
            <Camera className="h-3.5 w-3.5" /> {t("video.route.snapshot")}
          </Button>
        </div>
      }
    >
      <VideoPanel />

      <div className="grid gap-4 md:grid-cols-2">
        <Card>
          <CardHeader>
            <CardTitle>{t("video.route.encoder")}</CardTitle>
          </CardHeader>
          <CardContent>
            {configError ? (
              <ReadErrorCard message={t("video.route.configError", { error: configError })} />
            ) : (
            <div className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-sm">
              <div className="text-xs text-muted-foreground">{t("video.fields.codec")}</div>
              <div className="font-mono">{enc?.codec ?? "—"}</div>
              <div className="text-xs text-muted-foreground">{t("video.fields.resolution")}</div>
              <div className="font-mono">
                {enc?.width && enc?.height ? `${enc.width}×${enc.height}` : "—"}
              </div>
              <div className="text-xs text-muted-foreground">{t("video.fields.fps")}</div>
              <div className="font-mono">
                {enc?.fps != null ? fmtNum(enc.fps, 0) : "—"}
              </div>
              <div className="text-xs text-muted-foreground">{t("video.fields.bitrate")}</div>
              <div className="font-mono">{fmtBitrate(enc?.bitrate_kbps ?? null)}</div>
            </div>
            )}
          </CardContent>
        </Card>

        {radioCards && (
        <Card>
          <CardHeader>
            <CardTitle>{t("video.route.radio")}</CardTitle>
          </CardHeader>
          <CardContent>
            {configError ? (
              <ReadErrorCard message={t("video.route.configError", { error: configError })} />
            ) : (
            <div className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-sm">
              <div className="text-xs text-muted-foreground">{t("wfb.fields.channel")}</div>
              <div className="font-mono">{radio?.channel ?? "—"}</div>
              <div className="text-xs text-muted-foreground">{t("video.fields.band")}</div>
              <div className="font-mono">{radio?.band ?? "—"}</div>
              <div className="text-xs text-muted-foreground">{t("video.fields.mcsIndex")}</div>
              <div className="font-mono">{radio?.mcs_index ?? "—"}</div>
              <div className="text-xs text-muted-foreground">{t("video.fields.fecRatio")}</div>
              <div className="font-mono">{fecRatio}</div>
              <div className="text-xs text-muted-foreground">{t("video.fields.adaptiveBitrate")}</div>
              <div className="font-mono">
                {adaptive?.adaptive_bitrate_enabled == null
                  ? "—"
                  : adaptive.adaptive_bitrate_enabled
                    ? t("video.fields.on")
                    : t("video.fields.off")}
              </div>
              <div className="text-xs text-muted-foreground">{t("wfb.fields.txPower")}</div>
              <div className="font-mono">
                {radio?.tx_power_dbm != null ? `${radio.tx_power_dbm} dBm` : "—"}
              </div>
              <div className="text-xs text-muted-foreground">{t("video.fields.preset")}</div>
              <div className="font-mono">{radio?.preset ?? "—"}</div>
            </div>
            )}
          </CardContent>
        </Card>
        )}

        {radioCards && (
        <LinkTuningCard
          mcsIndex={radio?.mcs_index}
          fecK={radio?.fec_k}
          fecN={radio?.fec_n}
          preset={radio?.preset}
          adaptiveEnabled={config.data?.adaptive?.adaptive_bitrate_enabled}
          onChanged={() => void config.refetch()}
        />
        )}

        <Card>
          <CardHeader>
            <CardTitle>{t("video.route.latency")}</CardTitle>
          </CardHeader>
          <CardContent>
            <div className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-sm">
              <div className="text-xs text-muted-foreground">{t("video.fields.latest")}</div>
              <div className="font-mono">
                {latencyMs != null ? `${fmtNum(latencyMs, 0)} ms` : "—"}
              </div>
              <div className="text-xs text-muted-foreground">{t("video.fields.ewma")}</div>
              <div className="font-mono">
                {ewma != null ? `${fmtNum(ewma, 0)} ms` : "—"}
              </div>
              <div className="text-xs text-muted-foreground">{t("video.fields.samples")}</div>
              <div className="font-mono">{samples}</div>
              <div className="text-xs text-muted-foreground">{t("video.fields.source")}</div>
              <div className="font-mono">{latency.data?.source ?? "—"}</div>
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle>{t("video.route.camerasDetected")}</CardTitle>
          </CardHeader>
          <CardContent>
            {cameras.isError ? (
              <ReadErrorCard message={t("video.route.camerasReadFailed")} onRetry={() => void cameras.refetch()} />
            ) : camList.length === 0 ? (
              <p className="text-sm text-muted-foreground">
                {t("video.route.noCameras")}
              </p>
            ) : (
              <ul className="space-y-2 text-sm">
                {camList.map((cam) => (
                  <li
                    key={cam.device_path}
                    className="flex items-center justify-between gap-2 border-b border-border/40 pb-2 last:border-b-0 last:pb-0"
                  >
                    <div className="min-w-0">
                      <div className="font-medium truncate">{cam.label}</div>
                      <div className="text-xs text-muted-foreground font-mono">
                        {cam.device_path} · {cam.type}
                        {cam.width && cam.height
                          ? ` · ${cam.width}×${cam.height}`
                          : ""}
                      </div>
                    </div>
                    <Badge variant="neutral">{cam.type}</Badge>
                  </li>
                ))}
              </ul>
            )}
            {!cameras.isError && (
              <div className="mt-3 border-t border-border/40 pt-2 text-sm">
                <div className="text-xs text-muted-foreground">{t("video.route.assignments")}</div>
                {assigned.length === 0 ? (
                  <p className="text-xs text-muted-foreground">{t("video.route.noAssignments")}</p>
                ) : (
                  <ul className="font-mono text-xs">
                    {assigned.map((a) => (
                      <li key={a.role}>{t("video.route.assignment", { role: a.role, device: a.device })}</li>
                    ))}
                  </ul>
                )}
              </div>
            )}
          </CardContent>
        </Card>
      </div>

      {error && (
        <p className="text-sm text-destructive">{error}</p>
      )}
    </PageShell>
  );
}
