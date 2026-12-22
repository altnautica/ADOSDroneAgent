import { CloudflareTokenCard } from "@/components/settings/cloudflare-token-card";
import { TailscaleCard } from "@/components/settings/tailscale-card";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

/** Settings → Remote access: Tailscale first, a Cloudflare tunnel below it. */
export function RemoteAccessSettings() {
  return (
    <CardGrid>
      <TailscaleCard />
      <CloudflareTokenCard />
    </CardGrid>
  );
}
