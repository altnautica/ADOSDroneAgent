// The shell's banner slot, beside the reboot banner and the reach notice:
// agent unreachable and a drone's flight controller disconnected. A full-bleed
// screen (the Feed) has its own alert stack, so there only the agent-offline banner shows. The `err` and
// `warn` banners wrap to two lines and size in px times the chrome scale
// (root / 16, lib/ui-scale.ts). Off the flight screen it also carries the one-time
// aircraft setup offer.

import { AlertCircle, AlertTriangle } from "lucide-react";

import { SetupOfferBanner } from "@/components/shell/setup-offer-banner";
import { useChromeScale } from "@/lib/ui-scale";
import { bannerTextStyle, shellBanners } from "@/lib/shell-banners";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { useProfile } from "@ados/web-shared/use-profile.ts";
import { useReachStore } from "@/stores/reach-store";
import { useStatusStore } from "@/stores/status-store";
import "@ados/web-shared/i18n.ts";

export function BannerHost({ fullBleed = false }: { fullBleed?: boolean }) {
  const stale = useStatusStore((s) => s.stale);
  const hasStatus = useStatusStore((s) => s.status != null);
  const fcConnected = useStatusStore((s) => s.status?.fc_connected);
  const refusal = useReachStore((s) => s.refusal);
  const profile = useProfile();
  const scale = useChromeScale();

  const banners = shellBanners({ statusStale: stale, refusal, profile, fcConnected, hasStatus }).filter(
    (b) => !fullBleed || b.id === "agent-offline",
  );
  // The setup offer stays off the flight screen: a full-bleed host shows it never.
  const setupOffer = fullBleed ? null : <SetupOfferBanner />;
  if (banners.length === 0 && !setupOffer) return null;

  return (
    <div className={cn("flex shrink-0 flex-col", fullBleed && "pointer-events-auto")}>
      {banners.map((b) => {
        const Icon = b.severity === "err" ? AlertCircle : AlertTriangle;
        return (
          <div
            key={b.id}
            role="status"
            className={cn("flex items-center font-medium", b.severity === "err" ? "bg-err/20 text-err" : "bg-warn/20 text-warn")}
            style={{ gap: 8 * scale, padding: `${5 * scale}px ${12 * scale}px` }}
          >
            <Icon className="shrink-0" style={{ width: 16 * scale, height: 16 * scale }} aria-hidden />
            <span className="min-w-0" style={bannerTextStyle(scale)} data-testid="shell-banner-text">
              {b.message}
            </span>
          </div>
        );
      })}
      {setupOffer}
    </div>
  );
}
