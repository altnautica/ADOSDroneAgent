import { Camera, RefreshCw } from "lucide-react";
import { ReadErrorCard } from "@/components/read-error-card";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";
import { LinkTuningCard } from "@/components/panels/link-tuning-card";
import { RecorderCard } from "@/components/panels/recorder-card";
import { VideoPanel } from "@/components/panels/video-panel";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { useResource } from "@/hooks/use-resource";
import { assignmentRows, showsLongRangeRadio } from "@/lib/video-page";
import { fmtBitrate, fmtNum } from "@ados/web-shared/format.ts";
import { capturedLabel, fetchSnapshot } from "@ados/web-shared/api/snapshot.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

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
      help={t("video.route.blurb")}
      actions={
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
      <div className="card-grid-full">
        <VideoPanel />
      </div>
      {error && <p className="card-grid-full text-sm text-destructive">{error}</p>}

        <RecorderCard />

        <Card>
          <CardHeader>
            <CardTitle>{t("video.route.encoder")}</CardTitle>
          </CardHeader>
          <CardContent>
            {configError ? (
              <ReadErrorCard message={t("video.route.configError", { error: configError })} />
            ) : (
            <div>
              <StatRow label={t("video.fields.codec")} value={enc?.codec ?? "—"} />
              <StatRow label={t("video.fields.resolution")} value={enc?.width && enc?.height ? `${enc.width}×${enc.height}` : "—"} />
              <StatRow label={t("video.fields.fps")} value={enc?.fps != null ? fmtNum(enc.fps, 0) : "—"} />
              <StatRow label={t("video.fields.bitrate")} value={fmtBitrate(enc?.bitrate_kbps ?? null)} />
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
            <div>
              <StatRow label={t("wfb.fields.channel")} value={radio?.channel ?? "—"} />
              <StatRow label={t("video.fields.band")} value={radio?.band ?? "—"} />
              <StatRow label={t("video.fields.mcsIndex")} value={radio?.mcs_index ?? "—"} />
              <StatRow label={t("video.fields.fecRatio")} value={fecRatio} />
              <StatRow label={t("video.fields.adaptiveBitrate")} value={adaptive?.adaptive_bitrate_enabled == null
                  ? "—"
                  : adaptive.adaptive_bitrate_enabled
                    ? t("video.fields.on")
                    : t("video.fields.off")} />
              <StatRow label={t("wfb.fields.txPower")} value={radio?.tx_power_dbm != null ? `${radio.tx_power_dbm} dBm` : "—"} />
              <StatRow label={t("video.fields.preset")} value={radio?.preset ?? "—"} />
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
            <div>
              <StatRow label={t("video.fields.latest")} value={latencyMs != null ? `${fmtNum(latencyMs, 0)} ms` : "—"} />
              <StatRow label={t("video.fields.ewma")} value={ewma != null ? `${fmtNum(ewma, 0)} ms` : "—"} />
              <StatRow label={t("video.fields.samples")} value={samples} />
              <StatRow label={t("video.fields.source")} value={latency.data?.source ?? "—"} />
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
    </PageShell>
  );
}
