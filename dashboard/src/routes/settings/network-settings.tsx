import { useQuery } from "@tanstack/react-query";
import { useEffect, useMemo, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { FleetRouterCard } from "@/components/network/fleet-router-card";
import { NetworkUplinkPanel } from "@/components/network/network-uplink-panel";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { Switch } from "@/components/ui/switch";
import { WifiPanel } from "@/components/wifi/wifi-panel";
import { useNodeHostKind } from "@/hooks/use-node-host-kind";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { useStatus } from "@/hooks/use-status";
import { postApply } from "@ados/web-shared/api/apply-actions.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { getWifiStatus } from "@ados/web-shared/api/wifi.ts";
import { hotspotToggle } from "@ados/web-shared/settings/hotspot.ts";
import { hotspotSharesRadio, resolveHotspotSsid } from "@ados/web-shared/api/hotspot.ts";
import { getGsNetwork } from "@ados/web-shared/api/uplink.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

/** The networks of a personal computer are its owner's to set, so there the page
 *  holds only the router the drones use. */
export function NetworkSettings() {
  const { t } = useTranslation();
  const ground = useNodeIdentity().profile === "ground_station";
  if (useNodeHostKind() !== "personal") return <NodeNetworkSettings />;
  return ground ? (
    <CardGrid>
      <FleetRouterCard />
    </CardGrid>
  ) : (
    <p className="text-sm text-muted-foreground">{t("settings.fleetRouter.notHere")}</p>
  );
}

function NodeNetworkSettings() {
  const { t } = useTranslation();
  const status = useStatus();
  const wifiStatus = useQuery({
    queryKey: ["wifi", "status"],
    queryFn: () => getWifiStatus(),
    refetchInterval: 5_000,
  });

  // Undefined until the node reports it: an unread hotspot is not an off one.
  const reported = status.data?.network?.hotspot_enabled;
  const [hotspot, setHotspot] = useState(reported);
  const [busy, setBusy] = useState(false);
  const [pendingEnable, setPendingEnable] = useState(false);
  const [pendingDisable, setPendingDisable] = useState(false);

  useEffect(() => {
    if (reported !== undefined) setHotspot(reported);
  }, [reported]);

  // A ground station's live AP leg also names the interfaces its hotspot runs
  // on (never the WFB radio).
  const isGround = useNodeIdentity().profile === "ground_station";
  const gsNet = useQuery({
    queryKey: ["gs-network"],
    queryFn: () => getGsNetwork(),
    refetchInterval: 10_000,
    enabled: isGround,
  });
  const gsAp = isGround ? gsNet.data?.ap : null;
  const hotspotSsid = useMemo(() => resolveHotspotSsid(status.data?.network, gsAp), [status.data?.network, gsAp]);

  async function commitHotspot(next: boolean) {
    setBusy(true);
    try {
      const res = await postApply({ network: { hotspot_enabled: next } });
      const section = res.sections.network;
      if (!res.overall || !section?.ok) {
        setHotspot(!next);
        toast.err(section?.message ?? t("settings.network.hotspotFailed"));
      } else {
        toast.ok(section.message || t("settings.network.hotspotUpdated"));
      }
    } catch (err) {
      setHotspot(!next);
      toastFromError(err, t("settings.network.hotspotFailed"));
    } finally {
      setBusy(false);
    }
  }

  function onToggle(next: boolean) {
    // Turning the AP off drops every phone and laptop joined to it,
    // possibly this browser: confirm first.
    if (!next) {
      setPendingDisable(true);
      return;
    }
    // Turning the AP on takes over the Wi-Fi radio and drops a client link, so
    // it asks first unless the agent reports no such link.
    if (hotspotToggle(next, wifiStatus.data).kind === "confirm") {
      setPendingEnable(true);
      return;
    }
    setHotspot(true);
    void commitHotspot(true);
  }

  async function confirmEnable() {
    setHotspot(true);
    setPendingEnable(false);
    await commitHotspot(true);
  }

  return (
    <CardGrid>
      <NetworkUplinkPanel />

      <Card>
        <CardContent className="pt-4 space-y-3">
          <div className="flex items-start justify-between gap-4">
            <div className="space-y-2 min-w-0">
              <div className="text-sm font-medium">{t("settings.network.hotspotTitle")}</div>
              <div className="text-xs text-muted-foreground leading-relaxed">
                {hotspotSsid.known ? (
                  <Trans
                    i18nKey="settings.network.hotspotHintNamed"
                    values={{ ssid: hotspotSsid.ssid }}
                    components={{ code: <span className="font-mono" /> }}
                  />
                ) : (
                  t("settings.network.hotspotHintUnnamed")
                )}
                {hotspotSsid.iface ? (
                  <>
                    {" "}
                    <Trans
                      i18nKey="settings.network.hotspotHintIface"
                      values={{ iface: hotspotSsid.iface }}
                      components={{ code: <span className="font-mono" /> }}
                    />
                  </>
                ) : null}
              </div>
              {hotspot === false && hotspotSharesRadio(gsAp) ? (
                <div className="text-xs text-warn">
                  {t("settings.network.hotspotWarning")}
                </div>
              ) : null}
            </div>
            <div className="flex shrink-0 items-center gap-2">
              {hotspot === undefined ? <span className="text-xs text-muted-foreground">{t("common.dash")}</span> : null}
              <Switch
                checked={hotspot === true}
                onCheckedChange={onToggle}
                disabled={busy || hotspot === undefined}
                aria-label={t("settings.network.hotspotTitle")}
              />
            </div>
          </div>
          {status.isError ? <p className="text-xs text-destructive">{t("settings.network.hotspotUnread")}</p> : null}
        </CardContent>
      </Card>

      {isGround ? <FleetRouterCard /> : null}

      <WifiPanel />

      <ConfirmDialog
        open={pendingDisable}
        onOpenChange={setPendingDisable}
        title={t("settings.network.disableTitle")}
        description={t("settings.network.disableBody")}
        confirmLabel={t("settings.shared.confirm")}
        destructive
        onConfirm={async () => {
          setHotspot(false);
          await commitHotspot(false);
        }}
      />
      <ConfirmDialog
        open={pendingEnable}
        onOpenChange={(open) => {
          if (!open) setPendingEnable(false);
        }}
        title={t("settings.network.confirmTitle")}
        description={
          <Trans
            i18nKey={
              hotspotSsid.known
                ? "settings.network.confirmBodyNamed"
                : "settings.network.confirmBodyUnnamed"
            }
            values={{
              current: wifiStatus.data?.ssid ?? t("settings.network.aWifiNetwork"),
              ssid: hotspotSsid.known ? hotspotSsid.ssid : "",
            }}
            components={{
              current: <span className="font-mono font-medium" />,
              code: <span className="font-mono" />,
            }}
          />
        }
        confirmLabel={t("settings.network.confirmLabel")}
        destructive
        onConfirm={confirmEnable}
      />
    </CardGrid>
  );
}
