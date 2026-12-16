// Remote access on the System screen: Tailscale's state and published HTTPS
// address, or the Cloudflare tunnel, from `/api/status.remote_access`.
// Self-polling; setup lives in Settings → Remote access.

import { useCallback } from "react";
import { useTranslation } from "react-i18next";

import { EmptyNote, Row, SectionHeader } from "@/components/ui/data";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import type { AgentHeartbeat } from "@ados/web-shared/api/types.ts";
import "@ados/web-shared/i18n.ts";
import { remoteSummaryView } from "@ados/web-shared/settings/remote-access.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";

export function RemoteAccessCard() {
  const { t } = useTranslation();
  const status = useResource(
    useCallback((s: AbortSignal) => apiFetch<AgentHeartbeat>("/api/status", { signal: s }), []),
    10_000,
  );
  const view = remoteSummaryView(status.data?.remote_access);

  let rows = null;
  if (view?.kind === "tailscale") {
    const value =
      view.state === "running"
        ? t("remoteAccess.panel.running")
        : view.state === "waiting_approval"
          ? t("remoteAccess.panel.waitingApproval")
          : t("remoteAccess.panel.needsLogin");
    rows = (
      <>
        <Row
          label={t("remoteAccess.tailscale.title")}
          value={value}
          tone={view.state === "running" ? "ok" : view.state === "waiting_approval" ? "warn" : "muted"}
        />
        {view.url ? (
          <Row label={t("remoteAccess.tailscale.url")} value={view.url} />
        ) : view.state === "running" ? (
          <EmptyNote>{t("remoteAccess.panel.tailnetOnly")}</EmptyNote>
        ) : null}
      </>
    );
  } else if (view?.kind === "cloudflare") {
    rows = <EmptyNote>{t("remoteAccess.panel.cloudflareOn")}</EmptyNote>;
  } else if (view?.kind === "off") {
    rows = <EmptyNote>{t("remoteAccess.panel.notSetUp")}</EmptyNote>;
  }

  return (
    <div className="flex flex-col gap-[0.15rem]">
      <SectionHeader>{t("remoteAccess.title")}</SectionHeader>
      {rows}
    </div>
  );
}
