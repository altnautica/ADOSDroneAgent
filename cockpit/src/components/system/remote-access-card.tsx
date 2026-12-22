// Remote access on the System screen: Tailscale's state and published HTTPS
// address, or the Cloudflare tunnel, from `/api/status.remote_access`. Setup
// lives in Settings → Remote access.

import { useTranslation } from "react-i18next";

import type { RemoteAccessSummary } from "@ados/web-shared/agent-api.generated.ts";
import { DASH } from "@ados/web-shared/format.ts";
import "@ados/web-shared/i18n.ts";
import { remoteSummaryView } from "@ados/web-shared/settings/remote-access.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

import { SystemCard } from "./system-card";

export function RemoteAccessCard({ remote }: { remote: RemoteAccessSummary | undefined }) {
  const { t } = useTranslation();
  const view = remoteSummaryView(remote);

  let rows;
  if (view?.kind === "tailscale") {
    const value =
      view.state === "running"
        ? t("remoteAccess.panel.running")
        : view.state === "waiting_approval"
          ? t("remoteAccess.panel.waitingApproval")
          : t("remoteAccess.panel.needsLogin");
    rows = (
      <>
        <StatRow
          label={t("remoteAccess.tailscale.title")}
          value={value}
          tone={view.state === "waiting_approval" ? "warn" : undefined}
          mono={false}
        />
        {view.url ? (
          <StatRow label={t("remoteAccess.tailscale.url")} value={view.url} />
        ) : view.state === "running" ? (
          <p className="pt-[0.5rem] text-xs text-muted-foreground">{t("remoteAccess.panel.tailnetOnly")}</p>
        ) : null}
      </>
    );
  } else if (view?.kind === "cloudflare") {
    rows = <p className="text-xs text-muted-foreground">{t("remoteAccess.panel.cloudflareOn")}</p>;
  } else if (view?.kind === "off") {
    rows = <p className="text-xs text-muted-foreground">{t("remoteAccess.panel.notSetUp")}</p>;
  } else {
    rows = <p className="text-xs text-muted-foreground">{DASH}</p>;
  }

  return <SystemCard title={t("remoteAccess.title")}>{rows}</SystemCard>;
}
