import { Antenna } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import {
  Card,
  CardContent,
  CardHeader,
  CardTitle,
} from "@ados/web-shared/ui/card.tsx";
import { useResource } from "@/hooks/use-resource";
import { useNow } from "@/hooks/use-now";
import { useWfb, WFB_POLL_MS } from "@/hooks/use-wfb";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { radioPathLabel } from "@ados/web-shared/radio-path.ts";
import { wfbMeasured, wfbStale, wfbStateBadge } from "@/lib/wfb-state";
import { linkKeyStatusView } from "@ados/web-shared/link-key-status.ts";
import { fmtBitrate, fmtNum, fmtDbm } from "@ados/web-shared/format.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

export function WfbRxPanel() {
  const { t } = useTranslation();
  const wfb = useWfb();
  const now = useNow();
  // Agent down: the last read is not shown as current.
  const w = liveData(wfb, WFB_POLL_MS, now);
  const videoConfig = useResource<unknown>("video-config", "/api/video/config", 5_000);
  const keyStatus = linkKeyStatusView(videoConfig.data);

  const state = (w?.state ?? "unknown").toLowerCase();
  const stale = wfbStale(state);
  const iface = w?.interface ?? "";
  const radioPath = radioPathLabel(t, w);
  const channel = w?.actual_channel ?? null;
  const freq = w?.frequency_mhz ?? null;
  const rssi = w?.rssi_dbm ?? null;
  // Nothing decoded: loss, SNR and rate are not measured (a dash, never 0.0%).
  const measured = wfbMeasured(w as { packets_received?: number | null; link_diag?: string | null } | null);
  const snr = measured ? (w?.snr_db ?? null) : null;
  const noise = w?.noise_dbm ?? null;
  const loss = measured && typeof w?.loss_percent === "number" ? w.loss_percent : null;
  const fecRecovered = w?.fec_recovered ?? null;
  const fecFailed = w?.fec_failed ?? null;
  const bitrate = measured ? (w?.bitrate_kbps ?? null) : null;
  const restarts = w?.restart_count ?? 0;
  const adapterMissing =
    state === "disabled" || (state === "error" && !iface);

  const lossTone = loss == null || stale || loss < 1 ? undefined : loss < 5 ? "warn" : "err";

  const badge = wfbStateBadge(state);

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Antenna className="h-3.5 w-3.5" />
          {t("wfb.rx.title")}
          {badge && (
            <Badge variant={badge.variant} className="ml-auto">
              {badge.label}
            </Badge>
          )}
        </CardTitle>
      </CardHeader>
      <CardContent className={cn(stale && "opacity-50")}>
        {adapterMissing ? (
          <p className="text-xs text-muted-foreground">
            <Trans i18nKey="wfb.rx.notRunning" components={{ code: <code /> }} />
          </p>
        ) : (
          <div>
            <StatRow label={t("wfb.fields.interface")} value={iface || "—"} />

            {radioPath && (
              <StatRow label={t("wfb.fields.radioPath")} value={radioPath} />
            )}

            <StatRow label={t("wfb.fields.channel")} value={channel != null
                ? `${channel}${freq != null ? ` (${fmtNum(freq, 0)} MHz)` : ""}`
                : "—"} />

            <StatRow label={t("wfb.fields.rssi")} value={fmtDbm(rssi)} />

            {snr != null && (
              <StatRow label={t("wfb.fields.snr")} value={`${fmtNum(snr, 1)} dB`} />
            )}

            {noise != null && (
              <StatRow label={t("wfb.fields.noise")} value={fmtDbm(noise)} />
            )}

            <StatRow label={t("wfb.fields.bitrate")} value={bitrate != null ? fmtBitrate(bitrate) : "—"} />

            <StatRow
              label={t("wfb.fields.packetLoss")}
              value={loss != null ? `${fmtNum(loss, 1)}%` : "—"}
              tone={lossTone}
            />

            <StatRow
              label={t("wfb.fields.fec")}
              value={
                fecRecovered != null || fecFailed != null
                  ? t("wfb.rx.fecCounts", { recovered: fecRecovered ?? 0, failed: fecFailed ?? 0 })
                  : "—"
              }
            />

            {restarts > 0 && (
              <StatRow label={t("wfb.fields.restarts")} value={restarts} />
            )}

            {keyStatus && (
              <StatRow
                label={t("wfb.fields.linkKey")}
                value={t(keyStatus.labelKey)}
                tone={keyStatus.variant === "warn" ? "warn" : undefined}
                mono={false}
              />
            )}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
