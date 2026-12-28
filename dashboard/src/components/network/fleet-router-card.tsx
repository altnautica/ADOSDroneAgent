// The fleet router: the Wi-Fi name and passphrase the drones join with, and this
// computer's place on the router's network.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { SettingHead } from "@/components/settings/setting-head";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { useNodeHostKind } from "@/hooks/use-node-host-kind";
import { fleetRouterQuery } from "@/lib/fleet-router";
import type { FleetRouterUpdate, FleetRouterView } from "@ados/web-shared/agent-api.generated.ts";
import { putFleetRouter } from "@ados/web-shared/api/fleet-router.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { DASH } from "@ados/web-shared/format.ts";
import { choosesPort, routerFaults, routerUpdate, type FieldFault, type RouterDraft } from "@ados/web-shared/settings/fleet-router.ts";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

/** A field's fault, or its hint while it has none. */
function Note({ fault, missing, invalid, children }: { fault: FieldFault; missing: string; invalid: string; children?: ReactNode }) {
  if (fault === "invalid") return <p className="text-xs text-destructive">{invalid}</p>;
  if (fault === "missing") return <p className="text-xs text-warn">{missing}</p>;
  return children ? <p className="text-xs text-muted-foreground">{children}</p> : null;
}

function RouterForm({ view }: { view: FleetRouterView }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const personal = useNodeHostKind() === "personal";
  const [draft, setDraft] = useState<RouterDraft>({});
  const [saving, setSaving] = useState(false);
  const [askingOff, setAskingOff] = useState(false);
  // What the last save warned of. Only its own answer says it, not the polls.
  const [saveWarnings, setSaveWarnings] = useState<string[]>([]);

  const update = routerUpdate(view, draft);
  const faults = routerFaults(view, draft);
  const enabled = draft.enabled ?? view.enabled;
  const port = draft.interface ?? view.interface;
  // A warning the polls have taken over is gone once they stop giving it.
  const own = saveWarnings.filter((w) => !view.warnings.includes(w));
  if (own.length !== saveWarnings.length) setSaveWarnings(own);
  useDirtyGuard(update !== null || saving);

  const edit = (change: RouterDraft) => setDraft((d) => ({ ...d, ...change }));

  async function save(change: FleetRouterUpdate) {
    setSaving(true);
    try {
      const saved = await putFleetRouter(change);
      // A poll sent before the save would bring the old settings back.
      await qc.cancelQueries({ queryKey: fleetRouterQuery.queryKey });
      const known = saved.warnings.filter((w) => view.warnings.includes(w));
      qc.setQueryData(fleetRouterQuery.queryKey, { ...saved, warnings: known });
      setSaveWarnings(saved.warnings.filter((w) => !known.includes(w)));
      setDraft({});
      toast.ok(t("settings.shared.saved"));
    } catch (err) {
      toastFromError(err, t("settings.shared.saveFailed"));
      throw err;
    } finally {
      setSaving(false);
    }
  }

  return (
    <>
      <div className="flex items-center justify-between gap-4">
        <SettingHead title={t("settings.fleetRouter.enabled")} />
        <Switch
          checked={enabled}
          onCheckedChange={(next) => edit({ enabled: next })}
          disabled={saving}
          aria-label={t("settings.fleetRouter.enabled")}
        />
      </div>
      {personal && update?.enabled ? <p className="text-xs text-warn">{t("settings.fleetRouter.opensComputer")}</p> : null}

      <div className="space-y-1.5">
        <SettingHead title={t("settings.fleetRouter.ssid")} htmlFor="fleet-router-ssid" />
        <Input
          id="fleet-router-ssid"
          value={draft.ssid ?? view.ssid}
          onChange={(e) => edit({ ssid: e.target.value })}
          disabled={saving}
          autoComplete="off"
          spellCheck={false}
          aria-invalid={faults.ssid !== null}
        />
        <Note fault={faults.ssid} missing={t("settings.fleetRouter.ssidMissing")} invalid={t("settings.fleetRouter.ssidInvalid")} />
      </div>

      <div className="space-y-1.5">
        <SettingHead title={t("settings.fleetRouter.passphrase")} htmlFor="fleet-router-passphrase" />
        <Input
          id="fleet-router-passphrase"
          type="password"
          value={draft.passphrase ?? ""}
          onChange={(e) => edit({ passphrase: e.target.value })}
          disabled={saving}
          autoComplete="new-password"
          spellCheck={false}
          aria-invalid={faults.passphrase !== null}
        />
        <Note
          fault={faults.passphrase}
          missing={t("settings.fleetRouter.passphraseMissing")}
          invalid={t("settings.fleetRouter.passphraseInvalid")}
        >
          {view.passphrase_set ? t("settings.fleetRouter.passphraseSet") : null}
        </Note>
      </div>

      {choosesPort(view) ? (
        <div className="space-y-1.5">
          <SettingHead title={t("settings.fleetRouter.port")} htmlFor="fleet-router-port" />
          <select
            id="fleet-router-port"
            value={port}
            disabled={saving}
            onChange={(e) => edit({ interface: e.target.value })}
            className="h-9 w-full rounded-md border border-input bg-background px-2 text-sm disabled:opacity-50 max-md:h-11"
          >
            <option value="">{t("settings.fleetRouter.portAuto")}</option>
            {port === "" || view.ports.some((p) => p.mac === port) ? null : (
              <option value={port}>{t("settings.fleetRouter.portGone", { mac: port })}</option>
            )}
            {view.ports.map((p) => (
              <option key={p.mac} value={p.mac}>
                {t("settings.fleetRouter.portOption", { name: p.name, addr: p.addr ?? t("settings.fleetRouter.portNoAddress") })}
              </option>
            ))}
          </select>
        </div>
      ) : null}

      {/* A moved address is not the one to reserve: the warning names that. */}
      {view.enabled ? (
        <div>
          <StatRow label={t("settings.fleetRouter.address")} value={view.addr ?? DASH} />
          {view.addr !== null && view.warnings.length === 0 ? <p className="text-xs text-muted-foreground">{t("settings.fleetRouter.reserve")}</p> : null}
        </div>
      ) : null}
      {view.problem !== null ? (
        <p role="alert" className="text-sm text-destructive">
          {view.problem}
        </p>
      ) : null}
      {[...view.warnings, ...own].map((warning) => (
        <p key={warning} role="status" className="text-sm text-warn">
          {warning}
        </p>
      ))}

      <div className="flex items-center justify-end gap-3">
        {update ? <span className="text-xs text-muted-foreground">{t("settings.shared.unsavedChanges")}</span> : null}
        <Button
          disabled={saving || update === null || faults.ssid !== null || faults.passphrase !== null}
          onClick={() => {
            if (update?.enabled === false) setAskingOff(true);
            else if (update) void save(update).catch(() => undefined);
          }}
        >
          {saving ? t("settings.shared.saving") : t("settings.shared.save")}
        </Button>
      </div>
      <ConfirmDialog
        open={askingOff}
        onOpenChange={setAskingOff}
        title={t("settings.fleetRouter.offTitle")}
        description={t("settings.fleetRouter.offBody")}
        confirmLabel={t("settings.fleetRouter.offConfirm")}
        destructive
        onConfirm={() => (update ? save(update) : undefined)}
      />
    </>
  );
}

/** The router's settings on a ground station. A save on a personal computer
 *  restarts the node's web server once: the form stays through the failed polls,
 *  marked stale. */
export function FleetRouterCard() {
  const { t } = useTranslation();
  const router = useQuery(fleetRouterQuery);
  return (
    <Card>
      <CardContent className="space-y-4 pt-4">
        <SettingHead title={t("settings.fleetRouter.title")} help={t("settings.fleetRouter.help")}>
          {router.isError && router.data ? <Badge variant="warning">{t("cockpit.stale")}</Badge> : null}
        </SettingHead>
        {router.data ? (
          <RouterForm view={router.data} />
        ) : router.isError ? (
          <ReadErrorCard message={t("settings.fleetRouter.readFailed")} onRetry={() => void router.refetch()} />
        ) : (
          <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
        )}
      </CardContent>
    </Card>
  );
}
