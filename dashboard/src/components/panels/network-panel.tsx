import { Network as NetworkIcon } from "lucide-react";
import { useTranslation } from "react-i18next";

import { useNow } from "@/hooks/use-now";
import { STATUS_POLL_MS, useStatus } from "@/hooks/use-status";
import { DASH, fmtDbm } from "@ados/web-shared/format.ts";
import { readNotice } from "@ados/web-shared/home-cards.ts";
import { uplinkKindLabel } from "@ados/web-shared/state-labels.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

export function NetworkPanel() {
  const { t } = useTranslation();
  const status = useStatus();
  const now = useNow();
  // Agent down: the last addresses and signal are not shown as current.
  const net = liveData(status, STATUS_POLL_MS, now)?.network;
  const notice = readNotice(net !== undefined, !status.isLoading);
  const interfaces = Object.entries(net?.ip_addresses ?? {});

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <NetworkIcon className="h-3.5 w-3.5" />
          {t("panels.network.title")}
        </CardTitle>
      </CardHeader>
      <CardContent>
        <StatRow label={t("panels.network.uplink")} value={net?.uplink_kind ? uplinkKindLabel(net.uplink_kind) : DASH} mono={false} />
        <StatRow label={t("panels.network.rssi")} value={fmtDbm(net?.rssi_dbm)} />
        {interfaces.map(([iface, addr]) => (
          <StatRow key={iface} label={<span className="font-mono">{iface}</span>} value={addr || DASH} />
        ))}
        {notice === "failed" ? (
          <p className="pt-2 text-xs text-destructive">{t("cockpit.readFailed.network")}</p>
        ) : notice === "loading" ? (
          <p className="pt-2 text-xs text-muted-foreground">{t("common.loading")}</p>
        ) : interfaces.length === 0 ? (
          <p className="pt-2 text-xs text-muted-foreground">{t("panels.network.noInterfaces")}</p>
        ) : null}
      </CardContent>
    </Card>
  );
}
