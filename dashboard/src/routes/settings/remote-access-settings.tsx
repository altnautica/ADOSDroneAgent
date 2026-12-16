import { useTranslation } from "react-i18next";

import { CloudflareTokenCard } from "@/components/settings/cloudflare-token-card";
import { TailscaleCard } from "@/components/settings/tailscale-card";

/** Settings → Remote access: Tailscale first, a Cloudflare tunnel below it. */
export function RemoteAccessSettings() {
  const { t } = useTranslation();
  return (
    <div className="space-y-6">
      <p className="text-sm text-muted-foreground">{t("remoteAccess.blurb")}</p>
      <TailscaleCard />
      <CloudflareTokenCard />
    </div>
  );
}
