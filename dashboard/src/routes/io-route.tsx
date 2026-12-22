import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Bluetooth, Gamepad2, RefreshCw } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { KioskCard } from "@/components/settings/kiosk-card";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useNow } from "@/hooks/use-now";
import { useVehicleTelemetry, VEHICLE_TELEMETRY_POLL_MS } from "@/hooks/use-vehicle-telemetry";
import { primaryBlock, setPrimaryPad } from "@/lib/io-primary";
import {
  BT_SCAN_SECONDS,
  getGamepads,
  getPairedBt,
  pairBt,
  scanBt,
  unpairedFound,
  type BtDevice,
} from "@ados/web-shared/api/ground-io.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";

export function IoRoute() {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const [scanning, setScanning] = useState(false);
  const [scanError, setScanError] = useState<string | null>(null);
  const [found, setFound] = useState<BtDevice[] | null>(null);
  const [pairingMac, setPairingMac] = useState<string | null>(null);
  const [primaryBusy, setPrimaryBusy] = useState<string | null>(null);
  const [primaryTarget, setPrimaryTarget] = useState<{ id: string; name: string } | null>(null);
  const [armedPrompt, setArmedPrompt] = useState<{ resolve: (ok: boolean) => void } | null>(null);
  // Armed or unknown both block: an unknown arm state may be airborne, and a
  // reading kept past its poll is unknown.
  const tel = useVehicleTelemetry();
  const now = useNow();
  const block = primaryBlock(liveData(tel, VEHICLE_TELEMETRY_POLL_MS, now)?.armed);
  const blockText = block === "armed" ? t("io.gamepads.armedRefused") : t("io.gamepads.armedUnknown");

  const gamepads = useQuery({
    queryKey: ["io-gamepads"],
    queryFn: ({ signal }) => getGamepads(signal),
    refetchInterval: 5_000,
  });
  const bluetooth = useQuery({
    queryKey: ["io-bluetooth-paired"],
    queryFn: ({ signal }) => getPairedBt(signal),
    refetchInterval: 15_000,
  });

  const scan = async () => {
    setScanning(true);
    setScanError(null);
    try {
      setFound(await scanBt());
    } catch (e) {
      setScanError(e instanceof Error ? e.message : t("io.bluetooth.scanFailed"));
    } finally {
      setScanning(false);
    }
  };

  const pair = async (mac: string) => {
    setPairingMac(mac);
    try {
      const { outcome, error } = await pairBt(mac);
      if (outcome === "connected") toast.ok(t("io.bluetooth.pairedConnected"));
      else if (outcome === "pairedNotConnected") toast.err(t("io.bluetooth.pairedNotConnected"), error ?? undefined);
      else toast.err(t("io.bluetooth.pairingFailed"), error ?? undefined);
      await bluetooth.refetch();
    } catch (err) {
      toastFromError(err, t("io.bluetooth.pairingFailed"));
    } finally {
      setPairingMac(null);
    }
  };

  // Moving the primary moves RC input: confirmed, and refused while armed or
  // while the arm state is unknown.
  const makePrimary = async (deviceId: string) => {
    if (block) {
      toast.err(blockText);
      return;
    }
    setPrimaryBusy(deviceId);
    try {
      await setPrimaryPad(deviceId, () => {
        setPrimaryTarget(null);
        return new Promise<boolean>((resolve) => setArmedPrompt({ resolve }));
      });
      await gamepads.refetch();
    } catch (err) {
      toastFromError(err, t("io.gamepads.setPrimaryFailed"));
    } finally {
      setPrimaryBusy(null);
    }
  };

  const pads = gamepads.data?.devices ?? [];
  const paired = bluetooth.data ?? [];
  const nearby = unpairedFound(found ?? [], paired);

  return (
    <PageShell
      title={t("io.route.title")}
      help={t("io.route.blurb")}
      actions={
        <Button
          variant="outline"
          size="sm"
          onClick={() => {
            void gamepads.refetch();
            void bluetooth.refetch();
            void qc.invalidateQueries({ queryKey: ["io-display"] });
          }}
        >
          <RefreshCw className="h-3.5 w-3.5" /> {t("io.route.refresh")}
        </Button>
      }
    >
      <KioskCard />

      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <Gamepad2 className="h-3.5 w-3.5" />
            {t("io.gamepads.title")}
          </CardTitle>
        </CardHeader>
        <CardContent>
          {gamepads.isError ? (
            <p className="text-sm text-destructive">{t("io.gamepads.readFailed")}</p>
          ) : pads.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              {t("io.gamepads.empty")}
            </p>
          ) : (
            <ul className="space-y-2 text-sm">
              {pads.map((pad) => {
                const isPrimary = pad.deviceId === gamepads.data?.primaryId;
                return (
                  <li
                    key={pad.deviceId}
                    className="flex items-center justify-between gap-2 border-b border-border/40 pb-2 last:border-b-0 last:pb-0"
                  >
                    <div className="min-w-0">
                      <div className="font-medium truncate">
                        {pad.name || t("io.gamepads.unnamed")}
                        {pad.family === "rc_transmitter" ? (
                          <Badge variant="neutral" className="ml-2">{t("io.gamepads.rc_transmitter")}</Badge>
                        ) : null}
                      </div>
                      <div className="text-xs text-muted-foreground font-mono truncate">
                        {pad.path ?? pad.deviceId}
                      </div>
                    </div>
                    {isPrimary ? (
                      <Badge variant="success">{t("io.gamepads.primary")}</Badge>
                    ) : (
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={primaryBusy !== null}
                        onClick={() => setPrimaryTarget({ id: pad.deviceId, name: pad.name ?? t("io.gamepads.unnamed") })}
                      >
                        {primaryBusy === pad.deviceId ? t("io.gamepads.setting") : t("io.gamepads.makePrimary")}
                      </Button>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle className="flex items-center justify-between gap-2">
            <span className="flex items-center gap-2">
              <Bluetooth className="h-3.5 w-3.5" />
              {t("io.bluetooth.title")}
            </span>
            <Button
              variant="outline"
              size="sm"
              onClick={() => void scan()}
              disabled={scanning}
            >
              {scanning ? t("io.bluetooth.scanning", { seconds: BT_SCAN_SECONDS }) : t("io.bluetooth.scan")}
            </Button>
          </CardTitle>
        </CardHeader>
        <CardContent className="space-y-4">
          <div>
            <div className="text-xs text-muted-foreground mb-1.5">
              {t("io.bluetooth.pairedHeading")}
            </div>
            {bluetooth.isError ? (
              <ReadErrorCard message={t("io.bluetooth.readFailed")} onRetry={() => void bluetooth.refetch()} />
            ) : paired.length === 0 ? (
              <p className="text-sm text-muted-foreground">
                {t("io.bluetooth.noPaired")}
              </p>
            ) : (
              <ul className="space-y-2 text-sm">
                {paired.map((d) => (
                  <li
                    key={d.mac}
                    className="flex items-center justify-between gap-2 border-b border-border/40 pb-2 last:border-b-0 last:pb-0"
                  >
                    <div className="min-w-0">
                      <div className="font-medium truncate">{d.name || d.mac}</div>
                      <div className="text-xs text-muted-foreground font-mono truncate">
                        {d.mac}
                        {d.type ? ` · ${d.type}` : ""}
                      </div>
                    </div>
                    <Badge variant={d.connected ? "success" : "neutral"}>
                      {d.connected ? t("io.bluetooth.connected") : t("io.bluetooth.paired")}
                    </Badge>
                  </li>
                ))}
              </ul>
            )}
          </div>

          {found !== null && (
            <div>
              <div className="text-xs text-muted-foreground mb-1.5">
                {t("io.bluetooth.foundNearby")}
              </div>
              {nearby.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                  {t("io.bluetooth.noUnpaired")}
                </p>
              ) : (
                <ul className="space-y-2 text-sm">
                  {nearby.map((d) => (
                    <li
                      key={d.mac}
                      className="flex items-center justify-between gap-2 border-b border-border/40 pb-2 last:border-b-0 last:pb-0"
                    >
                      <div className="min-w-0">
                        <div className="font-medium truncate">{d.name || d.mac}</div>
                        <div className="text-xs text-muted-foreground font-mono truncate">
                          {d.mac}
                        </div>
                      </div>
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={pairingMac !== null}
                        onClick={() => void pair(d.mac)}
                      >
                        {pairingMac === d.mac ? t("io.bluetooth.pairing") : t("io.bluetooth.pair")}
                      </Button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          {scanError && <p className="text-xs text-destructive">{scanError}</p>}
        </CardContent>
      </Card>
      <ConfirmDialog
        open={primaryTarget !== null}
        onOpenChange={(open) => {
          if (!open) setPrimaryTarget(null);
        }}
        title={t("io.gamepads.primaryTitle", { name: primaryTarget?.name ?? "" })}
        description={block ? blockText : t("io.gamepads.primaryBody")}
        confirmLabel={t("io.gamepads.makePrimary")}
        onConfirm={() => (primaryTarget ? makePrimary(primaryTarget.id) : undefined)}
      />
      <ConfirmDialog
        open={armedPrompt !== null}
        onOpenChange={(open) => {
          if (!open) {
            armedPrompt?.resolve(false);
            setArmedPrompt(null);
          }
        }}
        title={t("settings.profile.armedTitle")}
        description={t("settings.shared.armedOverride")}
        confirmLabel={t("io.gamepads.makePrimary")}
        destructive
        onConfirm={() => armedPrompt?.resolve(true)}
      />
    </PageShell>
  );
}
