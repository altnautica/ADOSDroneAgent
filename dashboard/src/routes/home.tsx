import { CloudOff, Globe, RefreshCw } from "lucide-react";
import type { ComponentType, CSSProperties } from "react";
import { Trans, useTranslation } from "react-i18next";
import { Link } from "react-router-dom";

import { CapturePanel } from "@/components/panels/capture-panel";
import { CockpitLauncher } from "@/components/panels/cockpit-launcher";
import { ComputeJobsPanel, ComputeNodePanel } from "@/components/panels/compute-panels";
import { FcPanel } from "@/components/panels/fc-panel";
import { HardwarePanel } from "@/components/panels/hardware-panel";
import { MeshPanel } from "@/components/panels/mesh-panel";
import { NetworkPanel } from "@/components/panels/network-panel";
import { NodeSparklines } from "@/components/panels/node-sparklines";
import { RemoteAccessPanel } from "@/components/panels/remote-access-panel";
import { SensorsPanel } from "@/components/panels/sensors-panel";
import { ServicesPanel } from "@/components/panels/services-panel";
import { SourcesPanel } from "@/components/panels/sources-panel";
import { StatusTiles, VehicleStatus } from "@/components/panels/status-tiles";
import { VideoPanel } from "@/components/panels/video-panel";
import { WfbRxPanel } from "@/components/panels/wfb-rx-panel";
import { WfbTxPanel } from "@/components/panels/wfb-tx-panel";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useConfig } from "@/hooks/use-config";
import { useHeartbeat } from "@/hooks/use-heartbeat";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { useStatus } from "@/hooks/use-status";
import { homeRows, type HomeCardId } from "@/lib/home-rows";
import { refusalDetail } from "@/lib/refusal";
import { showsLongRangeRadio } from "@/lib/video-page";
import { useUiStore } from "@/stores/ui-store";
import { modeFromConfig, regionFromConfig } from "@ados/web-shared/api/region.ts";
import type { GroundRole, Profile } from "@ados/web-shared/api/types.ts";
import type { TileId } from "@ados/web-shared/status-tiles.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";

const CARDS: Record<HomeCardId, ComponentType> = {
  video: VideoPanel,
  fc: FcPanel,
  radioTx: WfbTxPanel,
  radioRx: WfbRxPanel,
  mesh: MeshPanel,
  sources: SourcesPanel,
  capture: CapturePanel,
  sensors: SensorsPanel,
  jobs: ComputeJobsPanel,
  computeNode: ComputeNodePanel,
  hardware: HardwarePanel,
  network: NetworkPanel,
  remote: RemoteAccessPanel,
  services: ServicesPanel,
};

export function HomeRoute() {
  const status = useStatus({ poll: true });
  const heartbeat = useHeartbeat();
  const { profile, role } = useNodeIdentity();
  const restarting = useUiStore((s) => s.restartPending !== null);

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

  // Which cards apply is not known until the agent names its profile.
  return profile === "auto" ? <HomeSkeleton /> : <NodeHome profile={profile} role={role} />;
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

function HomeSkeleton() {
  return (
    <div className="space-y-4" aria-busy="true" data-testid="home-skeleton">
      <Skeleton className="h-8 w-40" />
      <Skeleton className="h-20 w-full" />
      <div className="grid gap-4 lg:grid-cols-2">
        <Skeleton className="h-80" />
        <Skeleton className="h-80" />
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
        "inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs font-medium transition-colors max-md:min-h-11",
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

/** The status tiles that name parts a profile does not have. */
const HIDDEN_TILES: Partial<Record<Profile, readonly TileId[]>> = {
  visor: ["fc"],
  workstation: ["fc", "video"],
  compute: ["fc", "video"],
};

function NodeHome({ profile, role }: { profile: Profile; role: GroundRole }) {
  const { t } = useTranslation();
  const radio = showsLongRangeRadio(profile);
  const help =
    profile === "drone"
      ? t("home.droneSubtitle")
      : profile === "ground_station"
        ? t(`home.groundSubtitle.${role}`)
        : undefined;
  return (
    <PageShell variant="wide" title={t("home.title")} help={help} actions={radio ? <RegionChip /> : undefined}>
      <CockpitLauncher />
      {radio ? <VehicleStatus /> : null}
      <StatusTiles hide={HIDDEN_TILES[profile]} />
      <NodeSparklines profile={profile} />
      <div className="home-rows">
        {homeRows(profile, role).map((row) => (
          <div key={row.flatMap((c) => c.cards).join()} className="home-row">
            {row.map((cell) => (
              <div key={cell.cards.join()} style={{ "--span": cell.span } as CSSProperties}>
                {cell.cards.map((id) => {
                  const Panel = CARDS[id];
                  return <Panel key={id} />;
                })}
              </div>
            ))}
          </div>
        ))}
      </div>
    </PageShell>
  );
}
