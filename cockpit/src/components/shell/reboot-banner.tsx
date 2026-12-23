// The pending-restart banner. When a Settings write lands on a path a service
// reads only at startup, that path is recorded in the config store and this
// amber bar appears across the top of every screen — the honest surface: the
// panel never shows such a change as already live. It names the services that
// have to restart and offers to restart them, or the board when no single
// service reads a change (both guarded: tap arms, hold fires), and says when
// the request fails. It stays until the restart happened; a reboot is detected
// from the agent's uptime.

import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { RotateCw } from "lucide-react";

import { GuardedButton } from "@/components/ui/guarded-button";
import { useConfigStore } from "@/stores/config-store";
import { useStatusStore } from "@/stores/status-store";
import { getServices, restartService } from "@ados/web-shared/api/services.ts";
import { rebootAgent } from "@ados/web-shared/api/setup-actions.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { useConfigSchema } from "@ados/web-shared/config-schema.ts";
import "@ados/web-shared/i18n.ts";
import { configKeyLabel } from "@ados/web-shared/settings/config-words.ts";
import { restartPlan, serviceNames } from "@ados/web-shared/settings/restart.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";

const SERVICES_POLL_MS = 60_000;

export function RebootBanner({ floating = false }: { floating?: boolean }) {
  const waiting = useConfigStore((s) => s.pendingRebootPaths.length > 0);
  return waiting ? <Banner floating={floating} /> : null;
}

function Banner({ floating }: { floating: boolean }) {
  const { t } = useTranslation();
  const paths = useConfigStore((s) => s.pendingRebootPaths);
  const restarted = useConfigStore((s) => s.restartedUnits);
  const serviceRestarted = useConfigStore((s) => s.serviceRestarted);
  const clearReboot = useConfigStore((s) => s.clearReboot);
  const maybeAutoClear = useConfigStore((s) => s.maybeAutoClearReboot);
  const uptime = useStatusStore((s) => s.status?.system?.uptime_seconds ?? null);
  const [busy, setBusy] = useState(false);
  const { schema, error: schemaError } = useConfigSchema();
  // The services this node runs. A node that cannot list them answers none,
  // and every named service is then kept.
  const services = useResource(
    useCallback((s: AbortSignal) => getServices(s), []),
    SERVICES_POLL_MS,
  );

  // Clear the banner once the box's uptime proves it rebooted after the change.
  useEffect(() => {
    maybeAutoClear(uptime);
  }, [uptime, maybeAutoClear]);

  const names = services.data?.services.map((s) => s.name) ?? [];
  const plan = restartPlan(schema, paths, names.length > 0 ? names : null);
  const units = plan.units.filter((u) => !restarted.includes(u));
  const nothing = schema !== null && services.ready && !plan.node && units.length === 0;
  useEffect(() => {
    if (nothing) clearReboot();
  }, [nothing, clearReboot]);
  if (nothing || (schema === null && schemaError === null)) return null;

  const reboot = async () => {
    setBusy(true);
    // If the board never goes down, return to the armed state so the operator
    // can retry rather than sit on "Rebooting…".
    window.setTimeout(() => setBusy(false), 25_000);
    try {
      await rebootAgent();
      toast.ok(t("diagnostics.reboot.queued"), t("cockpit.system.rebootDetail"));
    } catch (err) {
      setBusy(false);
      toastFromError(err, t("diagnostics.reboot.failed"));
    }
  };

  const restart = async () => {
    setBusy(true);
    try {
      for (const unit of units) {
        const verdict = await restartService(unit);
        if (!verdict.ok) {
          toast.err(t("settings.restart.failed"), verdict.message ?? undefined);
          return;
        }
        serviceRestarted(unit);
      }
      toast.ok(t("settings.restart.done"));
    } catch (err) {
      toastFromError(err, t("settings.restart.failed"));
    } finally {
      setBusy(false);
    }
  };

  const title = busy
    ? t(plan.node ? "diagnostics.reboot.rebooting" : "settings.restart.restarting")
    : plan.node
      ? t("cockpit.shell.rebootPending")
      : t("settings.restart.pendingShort", serviceNames(units));

  return (
    <div
      className={cn(
        "flex shrink-0 items-center gap-[0.5rem] bg-warn/20 px-[0.6rem] py-[0.3rem] text-warn",
        floating && "pointer-events-auto backdrop-blur-sm",
      )}
    >
      <RotateCw className={cn("h-[1.1rem] w-[1.1rem] shrink-0", busy && "animate-spin")} aria-hidden />
      <div className="min-w-0 flex-1">
        <div className="truncate text-[0.85rem] font-medium">{title}</div>
        <div className="truncate text-[0.85rem] opacity-80">{paths.map(configKeyLabel).join(", ")}</div>
      </div>
      {busy ? null : plan.node ? (
        <GuardedButton
          label={t("diagnostics.reboot.button")}
          guardLabel={t("cockpit.shell.rebootGuard")}
          icon={RotateCw}
          onFired={() => void reboot()}
        />
      ) : (
        <GuardedButton
          label={t("settings.restart.now")}
          guardLabel={t("cockpit.system.restartGuard")}
          icon={RotateCw}
          onFired={() => void restart()}
        />
      )}
    </div>
  );
}
