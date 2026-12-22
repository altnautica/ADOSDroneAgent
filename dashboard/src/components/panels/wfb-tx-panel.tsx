import { Antenna } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import {
  Card,
  CardContent,
  CardHeader,
  CardTitle,
} from "@ados/web-shared/ui/card.tsx";
import { useNow } from "@/hooks/use-now";
import { useWfb, WFB_POLL_MS } from "@/hooks/use-wfb";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { radioPathLabel } from "@ados/web-shared/radio-path.ts";
import { wfbStale, wfbStateBadge } from "@/lib/wfb-state";
import { fmtBitrate, fmtNum } from "@ados/web-shared/format.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

export function WfbTxPanel() {
  const { t } = useTranslation();
  const wfb = useWfb();
  const now = useNow();
  // Agent down: the last read is not shown as current.
  const w = liveData(wfb, WFB_POLL_MS, now);

  const state = (w?.state ?? "unknown").toLowerCase();
  const stale = wfbStale(state);
  const iface = w?.interface ?? "";
  const radioPath = radioPathLabel(t, w);
  const channel = w?.actual_channel ?? null;
  const freq = w?.frequency_mhz ?? null;
  const bw = w?.bandwidth_mhz ?? null;
  const txPower = w?.tx_power_dbm ?? null;
  const txPowerMax = w?.tx_power_max_dbm ?? null;
  const mcs = w?.mcs_index ?? null;
  const regDomain = w?.regulatory_domain ?? "";
  const bitrate = w?.bitrate_kbps ?? null;
  const restarts = w?.restart_count ?? 0;

  const adapterMissing =
    state === "disabled" || (state === "error" && !iface);

  const badge = wfbStateBadge(state);

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Antenna className="h-3.5 w-3.5" />
          {t("wfb.tx.title")}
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
            <Trans i18nKey="wfb.tx.notRunning" components={{ code: <code /> }} />
          </p>
        ) : (
          <div>
            <StatRow label={t("wfb.fields.interface")} value={iface || "—"} />

            {radioPath && (
              <StatRow label={t("wfb.fields.radioPath")} value={radioPath} />
            )}

            <StatRow label={t("wfb.fields.channel")} value={channel != null
                ? `${channel}${freq ? ` (${fmtNum(freq, 0)} MHz)` : ""}`
                : "—"} />

            {bw != null && bw > 0 && (
              <StatRow label={t("wfb.fields.bandwidth")} value={`${fmtNum(bw, 0)} MHz`} />
            )}

            <StatRow
              label={t("wfb.fields.txPower")}
              value={
                txPower != null
                  ? `${fmtNum(txPower, 0)} dBm${txPowerMax != null ? ` / ${fmtNum(txPowerMax, 0)}` : ""}`
                  : "—"
              }
            />

            {mcs != null && (
              <StatRow label={t("wfb.fields.mcs")} value={mcs} />
            )}

            {regDomain && (
              <StatRow label={t("wfb.fields.domain")} value={regDomain} />
            )}

            <StatRow label={t("wfb.fields.bitrate")} value={fmtBitrate(bitrate)} />

            {restarts > 0 && (
              <StatRow label={t("wfb.fields.restarts")} value={restarts} />
            )}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
