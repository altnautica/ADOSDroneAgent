import { Network } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router-dom";

import { Badge } from "@/components/ui/badge";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { useHeartbeat } from "@/hooks/use-heartbeat";
import { remoteSummaryView } from "@ados/web-shared/settings/remote-access.ts";

/** Home: how this node is reached from off its own network (Tailscale, a
 *  Cloudflare tunnel, or not at all), with the way into the setup page. */
export function RemoteAccessPanel() {
  const { t } = useTranslation();
  const heartbeat = useHeartbeat();
  const view = remoteSummaryView(heartbeat.data?.remote_access);

  let body;
  if (!view) {
    body = <p className="text-xs text-muted-foreground">—</p>;
  } else if (view.kind === "tailscale") {
    const badge =
      view.state === "running" ? (
        <Badge variant="success">{t("remoteAccess.panel.running")}</Badge>
      ) : view.state === "waiting_approval" ? (
        <Badge variant="warning">{t("remoteAccess.panel.waitingApproval")}</Badge>
      ) : (
        <Badge variant="neutral">{t("remoteAccess.panel.needsLogin")}</Badge>
      );
    body = (
      <>
        <div className="flex items-baseline justify-between text-sm">
          <span className="text-xs text-muted-foreground">{t("remoteAccess.tailscale.title")}</span>
          {badge}
        </div>
        {view.url ? (
          <a href={view.url} target="_blank" rel="noreferrer" className="block font-mono text-xs break-all text-primary hover:underline">
            {view.url}
          </a>
        ) : view.state === "running" ? (
          <p className="text-xs text-muted-foreground">{t("remoteAccess.panel.tailnetOnly")}</p>
        ) : null}
      </>
    );
  } else if (view.kind === "cloudflare") {
    body = <p className="text-sm">{t("remoteAccess.panel.cloudflareOn")}</p>;
  } else {
    body = <p className="text-xs text-muted-foreground">{t("remoteAccess.panel.notSetUp")}</p>;
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Network className="h-3.5 w-3.5" />
          {t("remoteAccess.title")}
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-2.5">
        {body}
        <Link to="/settings/remote-access" className="inline-block text-xs text-primary hover:underline">
          {t("remoteAccess.panel.openSettings")}
        </Link>
      </CardContent>
    </Card>
  );
}
