import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfigToggle } from "@/components/settings/config-fields";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";
import { useConfig } from "@/hooks/use-config";
import { getMacAdapters, pinMac, unpinMac, type MacAdapter } from "@ados/web-shared/api/mac-pin.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

const ADAPTERS_KEY = ["mac-adapters"] as const;

function StateBadge({ state }: { state: string }) {
  const variant =
    state === "pinned"
      ? "success"
      : state === "candidate" || state === "deferred"
        ? "warning"
        : "neutral";
  return (
    <Badge variant={variant}>
      {state}
    </Badge>
  );
}

function AdapterCard({
  adapter,
  onPin,
  onUnpin,
  busyIface,
}: {
  adapter: MacAdapter;
  onPin: (iface: string) => void;
  onUnpin: (iface: string) => void;
  busyIface: string | null;
}) {
  const { t } = useTranslation();
  const state = adapter.state ?? "stable";
  const iface = adapter.name ?? null;
  const busy = iface !== null && busyIface === iface;
  const title = adapter.name || adapter.vidpid || t("settingsMore.macPin.unknownAdapter");

  return (
    <Card>
      <CardContent className="space-y-2 pt-4">
        <div className="flex items-center justify-between gap-3">
          <span className="font-mono text-sm">{title}</span>
          <StateBadge state={state} />
        </div>
        <div>
          {adapter.vidpid && <StatRow label={t("settingsMore.macPin.chipset")} value={adapter.vidpid} />}
          {adapter.pinnedMac && <StatRow label={t("settingsMore.macPin.pinnedMac")} value={adapter.pinnedMac} />}
          {adapter.lastSeenMac && adapter.lastSeenMac !== adapter.pinnedMac && (
            <StatRow label={t("settingsMore.macPin.currentMac")} value={adapter.lastSeenMac} />
          )}
          {adapter.source && <StatRow label={t("settingsMore.macPin.source")} value={adapter.source} mono={false} />}
        </div>
        {adapter.deferredReason && (
          <p className="text-xs text-warn">{t("settingsMore.macPin.deferred", { reason: adapter.deferredReason })}</p>
        )}
        {state === "candidate" && (
          <div className="flex items-center gap-3 pt-1">
            <Button
              variant="outline"
              size="sm"
              disabled={!iface || busy}
              onClick={() => iface && onPin(iface)}
            >
              {busy ? t("settingsMore.macPin.pinning") : t("settingsMore.macPin.pinNextBoot")}
            </Button>
            <span className="text-xs text-muted-foreground">
              {t("settingsMore.macPin.pinHint")}
            </span>
          </div>
        )}
        {state === "pinned" && (
          <div className="flex items-center gap-3 pt-1">
            <Button
              variant="outline"
              size="sm"
              disabled={!iface || busy}
              onClick={() => iface && onUnpin(iface)}
            >
              {busy ? t("settingsMore.macPin.removing") : t("settingsMore.macPin.unpin")}
            </Button>
            <span className="text-xs text-muted-foreground">
              {t("settingsMore.macPin.unpinHint")}
            </span>
          </div>
        )}
      </CardContent>
    </Card>
  );
}

export function MacPinSettings() {
  const { t } = useTranslation();
  const config = useConfig();
  const macPin = config.data?.network?.mac_pin;
  const [busyIface, setBusyIface] = useState<string | null>(null);

  const adapters = useQuery({
    queryKey: ADAPTERS_KEY,
    queryFn: () => getMacAdapters(),
    refetchInterval: 15_000,
  });

  async function onPin(iface: string) {
    setBusyIface(iface);
    try {
      const res = await pinMac(iface);
      toast.ok(res.note || t("settingsMore.macPin.pinned"));
      await adapters.refetch();
    } catch (err) {
      toastFromError(err, t("settingsMore.macPin.pinError"));
    } finally {
      setBusyIface(null);
    }
  }

  async function onUnpin(iface: string) {
    setBusyIface(iface);
    try {
      const res = await unpinMac(iface);
      // The unpin answers 200 even when half of it failed: a config the agent
      // could not write, or a next-boot .link it could not delete (networkd
      // would re-apply the old MAC at the next boot).
      const failure = res.link_error ?? res.persist_error;
      if (failure) {
        toast.err(t("settingsMore.macPin.stillPinned"), failure);
      } else {
        toast.ok(res.note || t("settingsMore.macPin.unpinned"));
      }
      await adapters.refetch();
    } catch (err) {
      toastFromError(err, t("settingsMore.macPin.unpinError"));
    } finally {
      setBusyIface(null);
    }
  }

  const list = adapters.data?.adapters;

  return (
    <CardGrid>
      {config.isError && (
        <ReadErrorCard message={t("cockpit.readFailed.config")} onRetry={() => void config.refetch()} />
      )}
      <Card>
        <CardContent className="pt-4 space-y-5">
          <ConfigToggle
            configKey="network.mac_pin.enabled"
            label={t("settingsMore.macPin.autoPinLabel")}
            hint={t("settingsMore.macPin.autoPinHint")}
            value={macPin?.enabled}
          />
          <div className="border-t border-border pt-5">
            <ConfigToggle
              configKey="network.mac_pin.apply_live_allowed"
              label={t("settingsMore.macPin.liveRetagLabel")}
              hint={t("settingsMore.macPin.liveRetagHint")}
              value={macPin?.apply_live_allowed}
              confirm={(next) =>
                next
                  ? { title: t("settingsMore.macPin.liveRetagConfirmTitle"), description: t("settingsMore.macPin.liveRetagConfirmBody") }
                  : null
              }
            />
          </div>
        </CardContent>
      </Card>

      <h2 className="card-grid-full text-sm font-medium">{t("settingsMore.macPin.trackedAdapters")}</h2>
      {adapters.isError ? (
        <ReadErrorCard message={t("settingsMore.macPin.readError")} onRetry={() => void adapters.refetch()} />
      ) : adapters.isLoading ? (
        <p className="text-xs text-muted-foreground">{t("settingsMore.macPin.reading")}</p>
      ) : !list || list.length === 0 ? (
        <p className="text-xs text-muted-foreground">{t("settingsMore.macPin.empty")}</p>
      ) : (
        list.map((a, idx) => (
          <AdapterCard
            key={a.usbPath || a.name || a.vidpid || String(idx)}
            adapter={a}
            onPin={onPin}
            onUnpin={onUnpin}
            busyIface={busyIface}
          />
        ))
      )}
      {list?.some((a) => a.pinnedMac) ? (
        <p className="card-grid-full text-xs text-muted-foreground">{t("settingsMore.macPin.pinnedFooter")}</p>
      ) : null}
    </CardGrid>
  );
}
