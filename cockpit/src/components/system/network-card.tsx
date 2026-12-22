// The node's network on the System screen: uplink kind, its RSSI and every
// interface address, from the setup status.

import { useTranslation } from "react-i18next";

import type { SetupStatus } from "@ados/web-shared/agent-api.generated.ts";
import { DASH, fmtDbm } from "@ados/web-shared/format.ts";
import { readNotice } from "@ados/web-shared/home-cards.ts";
import "@ados/web-shared/i18n.ts";
import { uplinkKindLabel } from "@ados/web-shared/state-labels.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

import { SystemCard } from "./system-card";

export function NetworkCard({
  setup,
  settled,
}: {
  /** The setup status while live, else null. */
  setup: SetupStatus | null;
  /** The read has answered or failed at least once. */
  settled: boolean;
}) {
  const { t } = useTranslation();
  const net = setup?.network;
  const interfaces = Object.entries(net?.ip_addresses ?? {});
  const notice = readNotice(net != null, settled);

  return (
    <SystemCard title={t("panels.network.title")}>
      <StatRow label={t("panels.network.uplink")} value={net?.uplink_kind ? uplinkKindLabel(net.uplink_kind) : DASH} mono={false} />
      <StatRow label={t("panels.network.rssi")} value={fmtDbm(net?.rssi_dbm ?? null)} />
      {interfaces.map(([iface, addr]) => (
        <StatRow key={iface} label={<span className="font-mono">{iface}</span>} value={addr || DASH} />
      ))}
      {notice === "failed" ? (
        <p className="pt-[0.5rem] text-xs text-err">{t("cockpit.readFailed.network")}</p>
      ) : notice === "loading" ? (
        <p className="pt-[0.5rem] text-xs text-muted-foreground">{t("common.loading")}</p>
      ) : interfaces.length === 0 ? (
        <p className="pt-[0.5rem] text-xs text-muted-foreground">{t("panels.network.noInterfaces")}</p>
      ) : null}
    </SystemCard>
  );
}
