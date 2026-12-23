import { RotateCw } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { Button } from "@/components/ui/button";
import { useHeartbeat } from "@/hooks/use-heartbeat";
import { useRestartStore } from "@/stores/restart-store";
import { useUiStore } from "@/stores/ui-store";
import { getServices, restartService } from "@ados/web-shared/api/services.ts";
import { rebootAgent } from "@ados/web-shared/api/setup-actions.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { useConfigSchema } from "@ados/web-shared/config-schema.ts";
import { configKeyLabel } from "@ados/web-shared/settings/config-words.ts";
import { restartPlan, serviceNames } from "@ados/web-shared/settings/restart.ts";
import { useQuery } from "@tanstack/react-query";

/** The saved settings that wait for a restart, the services that have to
 *  restart, and the button that does it. */
export function PendingRestartBanner() {
  const waiting = useRestartStore((s) => s.keys.length > 0);
  const restarting = useUiStore((s) => s.restartPending !== null);
  return waiting && !restarting ? <Banner /> : null;
}

function Banner() {
  const { t } = useTranslation();
  const keys = useRestartStore((s) => s.keys);
  const done = useRestartStore((s) => s.done);
  const restarted = useRestartStore((s) => s.restarted);
  const clear = useRestartStore((s) => s.clear);
  const beginRestart = useUiStore((s) => s.beginRestart);
  const heartbeat = useHeartbeat();
  const { schema } = useConfigSchema();
  // The services this node runs; a node that cannot list them answers none,
  // and every named service is then kept.
  const services = useQuery({ queryKey: ["service-names"], queryFn: ({ signal }) => getServices(signal), staleTime: 60_000 });
  const [busy, setBusy] = useState(false);
  const [asking, setAsking] = useState(false);

  const names = services.data?.services.map((s) => s.name) ?? [];
  const plan = restartPlan(schema, keys, names.length > 0 ? names : null);
  const units = plan.units.filter((u) => !done.includes(u));
  const nothing = schema !== null && !services.isPending && !plan.node && units.length === 0;
  useEffect(() => {
    if (nothing) clear();
  }, [nothing, clear]);
  if (schema === null || nothing) return null;

  async function restartServices() {
    setBusy(true);
    try {
      for (const unit of units) {
        const verdict = await restartService(unit);
        if (!verdict.ok) {
          toast.err(t("settings.restart.failed"), verdict.message ?? undefined);
          return;
        }
        restarted(unit);
      }
      clear();
      toast.ok(t("settings.restart.done"));
    } catch (err) {
      toastFromError(err, t("settings.restart.failed"));
    } finally {
      setBusy(false);
    }
  }

  async function restartNode() {
    try {
      await rebootAgent();
      beginRestart("reboot", heartbeat.data?.uptime_seconds ?? null);
      clear();
    } catch (err) {
      toastFromError(err, t("diagnostics.reboot.failed"));
      throw err;
    }
  }

  const settings = keys.map(configKeyLabel).join(", ");
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-md border border-warn/40 bg-warn/10 px-3 py-2 text-sm text-warn" role="status">
      <RotateCw className="h-4 w-4 shrink-0" aria-hidden />
      <span className="min-w-56 flex-1">
        {plan.node ? t("settings.restart.pendingNode", { settings }) : t("settings.restart.pending", { ...serviceNames(units), settings })}
      </span>
      <Button size="sm" variant="ghost" disabled={busy} onClick={clear}>
        {t("settings.restart.later")}
      </Button>
      <Button size="sm" variant="outline" className="text-foreground" disabled={busy} onClick={() => (plan.node ? setAsking(true) : void restartServices())}>
        {busy ? t("settings.restart.restarting") : plan.node ? t("settings.restart.node") : t("settings.restart.now")}
      </Button>
      <ConfirmDialog
        open={asking}
        onOpenChange={setAsking}
        title={t("diagnostics.reboot.confirmTitle")}
        description={t("diagnostics.reboot.confirmDescription")}
        confirmLabel={t("diagnostics.reboot.confirm")}
        destructive
        onConfirm={restartNode}
      />
    </div>
  );
}
