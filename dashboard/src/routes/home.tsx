import { CloudOff, Globe, RefreshCw } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";
import { Link } from "react-router-dom";

import { CloudPanel } from "@/components/panels/cloud-panel";
import { CockpitLauncher } from "@/components/panels/cockpit-launcher";
import { FcPanel } from "@/components/panels/fc-panel";
import { HardwarePanel } from "@/components/panels/hardware-panel";
import { MeshPanel } from "@/components/panels/mesh-panel";
import { NetworkPanel } from "@/components/panels/network-panel";
import { ServicesPanel } from "@/components/panels/services-panel";
import { SourcesPanel } from "@/components/panels/sources-panel";
import { SparklinesRow } from "@/components/panels/sparklines-row";
import { StatusTiles } from "@/components/panels/status-tiles";
import { VideoPanel } from "@/components/panels/video-panel";
import { WfbRxPanel } from "@/components/panels/wfb-rx-panel";
import { WfbTxPanel } from "@/components/panels/wfb-tx-panel";
import { Button } from "@/components/ui/button";
import { useCloudPostureNudge } from "@/hooks/use-cloud-posture-nudge";
import { useConfig } from "@/hooks/use-config";
import { useHeartbeat } from "@/hooks/use-heartbeat";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { useStatus } from "@/hooks/use-status";
import { refusalDetail } from "@/lib/refusal";
import { cn } from "@/lib/utils";
import { useUiStore } from "@/stores/ui-store";
import { modeFromConfig, regionFromConfig } from "@ados/web-shared/api/region.ts";

export function HomeRoute() {
  const status = useStatus({ poll: true });
  const heartbeat = useHeartbeat();
  const { profile, role } = useNodeIdentity();
  const restarting = useUiStore((s) => s.restartPending !== null);
  // One-shot prompt for agents still on the legacy `cloud` posture.
  // The hook self-gates and runs at most once per agent.
  useCloudPostureNudge(status.data?.cloud_choice?.mode);

  // Coherent agent-offline state: when the heartbeat has errored AND
  // we have no cached data, render a single page-level message instead
  // of a grid of "—" panels that look broken.
  const offline =
    heartbeat.isError && !heartbeat.data && status.isError && !status.data;
  if (offline) {
    // An agent that ANSWERED and refused is not an agent that is unreachable,
    // and telling the operator to go check the power and the network about a
    // board that just replied sends them to look at the wrong thing entirely.
    // The access gate normally intercepts a refusal before this renders; this
    // is the backstop for the case where it does not, and it must still say
    // what actually happened.
    const refusal = refusalDetail(status.error) ?? refusalDetail(heartbeat.error);
    return <OfflineHome refusal={refusal} restarting={restarting} onRetry={() => {
      heartbeat.refetch();
      status.refetch();
    }} />;
  }

  return profile === "ground_station" ? <GroundHome role={role} /> : <DroneHome />;
}

function OfflineHome({
  refusal,
  restarting,
  onRetry,
}: {
  refusal: string | null;
  restarting: boolean;
  onRetry: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="max-w-2xl mx-auto py-12">
      <div className="rounded-lg border border-border bg-muted/20 p-8 flex flex-col items-center text-center space-y-4">
        <div className="h-12 w-12 rounded-full bg-destructive/10 flex items-center justify-center">
          <CloudOff className="h-6 w-6 text-destructive" />
        </div>
        <div>
          <h1 className="text-xl font-semibold tracking-tight">
            {refusal
              ? t("home.offline.accessNotSetUp")
              : restarting
                ? t("layout.restart.offlineTitle")
                : t("home.offline.unreachable")}
          </h1>
          {refusal ? (
            <p className="text-sm text-muted-foreground mt-2 max-w-sm">
              {t("home.offline.refusedBody", { refusal })}
            </p>
          ) : restarting ? (
            <p className="text-sm text-muted-foreground mt-2 max-w-sm">{t("layout.restart.offlineBody")}</p>
          ) : (
            <p className="text-sm text-muted-foreground mt-2 max-w-sm">
              <Trans
                i18nKey="home.offline.unreachableBody"
                components={{ mono: <span className="font-mono" /> }}
              />
            </p>
          )}
        </div>
        <Button variant="outline" size="sm" onClick={onRetry}>
          <RefreshCw className="h-3.5 w-3.5" />
          {t("common.retry")}
        </Button>
      </div>
    </div>
  );
}

// Compact chip showing the operating-region RF posture. Amber when the
// radio is unrestricted (operator-responsibility framing), neutral when
// a region is pinned. Links to the Region settings page.
function RegionChip() {
  const { t } = useTranslation();
  const config = useConfig();
  // The posture shows only once the config is read: an unread config never
  // reads as Unrestricted.
  if (!config.data || config.isError) return null;
  const reg = config.data.network?.regulatory;
  const mode = modeFromConfig(reg);
  const region = regionFromConfig(reg);
  const unrestricted = mode !== "region" || !region;

  return (
    <Link
      to="/settings/region"
      title={
        unrestricted
          ? t("home.region.unrestrictedTitle")
          : t("home.region.pinnedTitle", { region })
      }
      className={cn(
        "inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs font-medium transition-colors",
        unrestricted
          ? "border-warn/60 text-warn hover:bg-warn/10"
          : "border-border bg-card text-muted-foreground hover:bg-accent/30",
      )}
    >
      <Globe className="h-3.5 w-3.5" />
      {unrestricted ? t("home.region.unrestricted") : t("home.region.pinned", { region })}
    </Link>
  );
}

function DroneHome() {
  const { t } = useTranslation();
  return (
    <div className="space-y-4 max-w-[1400px]">
      <CockpitLauncher />

      <header className="flex items-start justify-between gap-4">
        <div>
          <h1 className="text-xl font-semibold tracking-tight">{t("home.title")}</h1>
          <p className="text-sm text-muted-foreground">{t("home.droneSubtitle")}</p>
        </div>
        <RegionChip />
      </header>

      <StatusTiles />
      <SparklinesRow />

      <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-stretch">
        <div className="lg:col-span-7 xl:col-span-8">
          <VideoPanel />
        </div>
        <div className="lg:col-span-5 xl:col-span-4 flex flex-col gap-4">
          <FcPanel />
          <WfbTxPanel />
          <CloudPanel />
        </div>
        <div className="lg:col-span-6">
          <HardwarePanel />
        </div>
        <div className="lg:col-span-6">
          <NetworkPanel />
        </div>
        <div className="lg:col-span-12">
          <ServicesPanel />
        </div>
      </div>
    </div>
  );
}

function GroundHome({ role }: { role: "direct" | "relay" | "receiver" }) {
  const { t } = useTranslation();
  const subtitle =
    role === "receiver"
      ? t("home.groundSubtitle.receiver")
      : role === "relay"
        ? t("home.groundSubtitle.relay")
        : t("home.groundSubtitle.direct");

  return (
    <div className="space-y-4 max-w-[1400px]">
      <CockpitLauncher />

      <header className="flex items-start justify-between gap-4">
        <div>
          <h1 className="text-xl font-semibold tracking-tight">{t("home.title")}</h1>
          <p className="text-sm text-muted-foreground">{subtitle}</p>
        </div>
        <RegionChip />
      </header>

      <StatusTiles />
      <SparklinesRow />

      <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-stretch">
        <div className="lg:col-span-7 xl:col-span-8">
          <VideoPanel />
        </div>
        <div className="lg:col-span-5 xl:col-span-4 flex flex-col gap-4">
          <WfbRxPanel />
          <CloudPanel />
        </div>

        {(role === "relay" || role === "receiver") && (
          <div className="lg:col-span-6">
            <MeshPanel />
          </div>
        )}
        {role === "receiver" && (
          <div className="lg:col-span-6">
            <SourcesPanel />
          </div>
        )}

        <div className="lg:col-span-6">
          <HardwarePanel />
        </div>
        <div className="lg:col-span-6">
          <NetworkPanel />
        </div>
        <div className="lg:col-span-12">
          <ServicesPanel />
        </div>
      </div>
    </div>
  );
}
