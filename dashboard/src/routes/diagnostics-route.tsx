import {
  Cpu,
  HardDrive,
  MemoryStick,
  Power,
  RefreshCw,
  Thermometer,
} from "lucide-react";
import { useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { useHeartbeat } from "@/hooks/use-heartbeat";
import { useNow } from "@/hooks/use-now";
import { useResource } from "@/hooks/use-resource";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { serviceStateLabel, serviceStateTone, tempSensorLabel } from "@ados/web-shared/state-labels.ts";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { fmtNum } from "@ados/web-shared/format.ts";
import { rebootAgent } from "@ados/web-shared/api/setup-actions.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { useUiStore } from "@/stores/ui-store";

const SYSTEM_POLL_MS = 5_000;
const SERVICES_POLL_MS = 8_000;

const SERVICE_TONE = {
  ok: "border-border text-foreground",
  warn: "border-warn/40 text-warn",
  err: "border-destructive/40 text-destructive",
  idle: "border-border text-muted-foreground",
} as const;

// Every numeric field is null in the degraded body the agent serves when its
// metrics store is unreachable (`available: false`).
interface SystemSnapshot {
  cpu_percent: number | null;
  cpu_count: number | null;
  memory_total_mb: number | null;
  memory_used_mb: number | null;
  memory_percent: number | null;
  disk_total_gb: number | null;
  disk_used_gb: number | null;
  disk_percent: number | null;
  temperatures: Record<string, number>;
  available?: boolean;
}

// The restart route answers HTTP 200 for every outcome; the body's `status`
// carries the verdict (an unknown unit, a systemctl failure, a timeout and an
// unconfirmed restart are all `status: "error"`).
interface RestartResult {
  status: string;
  message?: string;
}

function pct(v: number | null | undefined): string {
  return v == null ? "—" : `${fmtNum(v, 0)}%`;
}

interface ServiceEntry {
  name: string;
  active: boolean;
  state: string;
  sub_state?: string;
  pid?: number | null;
}

interface ServicesResponse {
  services: ServiceEntry[];
  systemd_available?: boolean;
}

export function DiagnosticsRoute() {
  const { t } = useTranslation();
  const sys = useResource<SystemSnapshot>("system", "/api/system", SYSTEM_POLL_MS);
  const services = useResource<ServicesResponse | ServiceEntry[]>(
    "services",
    "/api/services",
    SERVICES_POLL_MS,
  );
  // Agent down: the last read is not shown as current (values dash out).
  const now = useNow();
  const sysData = liveData(sys, SYSTEM_POLL_MS, now);
  const heartbeat = useHeartbeat();
  const beginRestart = useUiStore((s) => s.beginRestart);
  const svcData = liveData(services, SERVICES_POLL_MS, now);

  const items: ServiceEntry[] = Array.isArray(svcData)
    ? svcData
    : (svcData?.services ?? []);
  const systemdAvailable: boolean = Array.isArray(svcData)
    ? true
    : (svcData?.systemd_available ?? true);

  const [busy, setBusy] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<
    | { kind: "reboot" }
    | { kind: "restart-service"; name: string }
    | null
  >(null);

  async function restartService(name: string) {
    setBusy(`restart:${name}`);
    try {
      const res = await apiFetch<RestartResult>(
        `/api/services/${encodeURIComponent(name)}/restart`,
        { method: "POST" },
      );
      if (res.status === "ok") {
        toast.ok(res.message || t("diagnostics.services.restarted", { name }));
      } else {
        toast.err(t("diagnostics.services.notRestarted", { name }), res.message);
      }
      services.refetch();
    } catch (err) {
      toastFromError(err, t("diagnostics.services.restartFailed"));
    } finally {
      setBusy(null);
    }
  }

  async function rebootBoard() {
    setBusy("reboot");
    try {
      await rebootAgent();
      beginRestart("reboot", heartbeat.data?.uptime_seconds ?? null);
      toast.ok(
        t("diagnostics.reboot.queued"),
        t("diagnostics.reboot.queuedDetail"),
      );
    } catch (err) {
      toastFromError(err, t("diagnostics.reboot.failed"));
    } finally {
      setBusy(null);
    }
  }

  const cpuPct = sysData?.cpu_percent ?? null;
  const memPct = sysData?.memory_percent ?? null;
  const diskPct = sysData?.disk_percent ?? null;
  const cpuTone =
    cpuPct != null && cpuPct > 80
      ? "err"
      : cpuPct != null && cpuPct > 60
        ? "warn"
        : "ok";
  const memTone =
    memPct != null && memPct > 80
      ? "err"
      : memPct != null && memPct > 60
        ? "warn"
        : "ok";
  const cpuCount = sysData?.cpu_count ?? null;
  const memUsed = sysData?.memory_used_mb ?? null;
  const memTotal = sysData?.memory_total_mb ?? null;
  const diskUsed = sysData?.disk_used_gb ?? null;
  const diskTotal = sysData?.disk_total_gb ?? null;

  const firstTemp = sysData
    ? Object.entries(sysData.temperatures)[0]
    : null;

  return (
    <PageShell
      title={t("diagnostics.page.title")}
      help={t("diagnostics.page.blurb")}
      variant="wide"
      actions={
        <Button
          variant="destructive"
          size="sm"
          disabled={busy === "reboot"}
          onClick={() => setConfirm({ kind: "reboot" })}
        >
          <Power className="h-3.5 w-3.5" />
          {busy === "reboot" ? t("diagnostics.reboot.rebooting") : t("diagnostics.reboot.button")}
        </Button>
      }
    >
      <div className="grid grid-cols-2 lg:grid-cols-4 gap-3">
        <MetricTile
          icon={Cpu}
          label={t("diagnostics.metrics.cpu")}
          value={pct(cpuPct)}
          sub={cpuCount != null ? t("diagnostics.metrics.cores", { count: cpuCount }) : ""}
          tone={cpuTone}
        />
        <MetricTile
          icon={MemoryStick}
          label={t("diagnostics.metrics.memory")}
          value={pct(memPct)}
          sub={
            memUsed != null && memTotal != null
              ? `${fmtNum(memUsed, 0)} / ${fmtNum(memTotal, 0)} MB`
              : ""
          }
          tone={memTone}
        />
        <MetricTile
          icon={HardDrive}
          label={t("diagnostics.metrics.disk")}
          value={pct(diskPct)}
          sub={
            diskUsed != null && diskTotal != null
              ? `${fmtNum(diskUsed, 1)} / ${fmtNum(diskTotal, 1)} GB`
              : ""
          }
          tone={diskPct != null && diskPct > 80 ? "warn" : "ok"}
        />
        <MetricTile
          icon={Thermometer}
          label={t("diagnostics.metrics.temp")}
          value={
            firstTemp
              ? `${fmtNum(firstTemp[1], 0)}°C`
              : "—"
          }
          sub={firstTemp ? tempSensorLabel(firstTemp[0]) : ""}
          tone={
            firstTemp && firstTemp[1] > 80
              ? "err"
              : firstTemp && firstTemp[1] > 65
                ? "warn"
                : "ok"
          }
        />
      </div>

      <Card>
        <CardContent className="pt-5 pb-5 space-y-3">
          <div className="flex items-center justify-between">
            <div className="text-sm font-semibold">{t("diagnostics.services.title")}</div>
            <Button
              variant="outline"
              size="sm"
              onClick={() => services.refetch()}
            >
              <RefreshCw className="h-3.5 w-3.5" />
              {t("diagnostics.services.refresh")}
            </Button>
          </div>

          {services.isLoading && (
            <p className="text-xs text-muted-foreground">{t("diagnostics.services.loading")}</p>
          )}

          {services.isError && (
            <div className="flex items-center justify-between gap-3 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
              <span>
                <Trans
                  i18nKey="diagnostics.services.unreachable"
                  components={{ code: <span className="font-mono" /> }}
                />
              </span>
              <Button
                variant="outline"
                size="sm"
                onClick={() => services.refetch()}
              >
                {t("diagnostics.services.retry")}
              </Button>
            </div>
          )}

          {!services.isLoading &&
            !services.isError &&
            items.length === 0 &&
            !systemdAvailable && (
              <p className="text-xs text-muted-foreground">
                <Trans
                  i18nKey="diagnostics.services.noSystemd"
                  components={{ code: <span className="font-mono" /> }}
                />
              </p>
            )}

          {!services.isLoading &&
            !services.isError &&
            items.length === 0 &&
            systemdAvailable && (
              <p className="text-xs text-muted-foreground">
                <Trans
                  i18nKey="diagnostics.services.none"
                  components={{ code: <span className="font-mono" /> }}
                />
              </p>
            )}

          {items.length > 0 && (
            <ul className="grid gap-x-6 lg:grid-cols-2">
              {items.map((svc) => (
                <li
                  key={svc.name}
                  className="flex items-center justify-between gap-3 border-b border-border/50 py-1"
                >
                  <span className="font-mono text-xs flex-1 truncate">
                    {svc.name}
                  </span>
                  <span
                    className={`text-xs px-1.5 py-0.5 rounded border ${SERVICE_TONE[serviceStateTone(svc.state)]}`}
                  >
                    {serviceStateLabel(svc.state)}
                  </span>
                  <Button
                    variant="ghost"
                    size="sm"
                    disabled={busy === `restart:${svc.name}`}
                    onClick={() =>
                      setConfirm({ kind: "restart-service", name: svc.name })
                    }
                  >
                    {busy === `restart:${svc.name}` ? "…" : t("diagnostics.services.restart")}
                  </Button>
                </li>
              ))}
            </ul>
          )}
        </CardContent>
      </Card>

      <ConfirmDialog
        open={confirm?.kind === "restart-service"}
        onOpenChange={(open) => {
          if (!open) setConfirm(null);
        }}
        title={
          confirm?.kind === "restart-service"
            ? t("diagnostics.services.confirmTitle", { name: confirm.name })
            : ""
        }
        description={t("diagnostics.services.confirmDescription")}
        confirmLabel={t("diagnostics.services.restart")}
        destructive
        onConfirm={async () => {
          if (confirm?.kind === "restart-service") {
            await restartService(confirm.name);
          }
        }}
      />

      <ConfirmDialog
        open={confirm?.kind === "reboot"}
        onOpenChange={(open) => {
          if (!open) setConfirm(null);
        }}
        title={t("diagnostics.reboot.confirmTitle")}
        description={t("diagnostics.reboot.confirmDescription")}
        confirmLabel={t("diagnostics.reboot.confirm")}
        destructive
        onConfirm={rebootBoard}
      />
    </PageShell>
  );
}

interface TileProps {
  icon: typeof Cpu;
  label: string;
  value: string;
  sub: string;
  tone: "ok" | "warn" | "err";
}

function MetricTile({ icon: Icon, label, value, sub, tone }: TileProps) {
  return (
    <Card>
      <CardContent className="pt-4 pb-4 space-y-1">
        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          <Icon className="h-3 w-3" />
          {label}
        </div>
        <div
          className={`font-mono text-xl tabular-nums ${
            tone === "err"
              ? "text-destructive"
              : tone === "warn"
                ? "text-warn"
                : ""
          }`}
        >
          {value}
        </div>
        {sub && (
          <div className="text-xs text-muted-foreground font-mono">
            {sub}
          </div>
        )}
      </CardContent>
    </Card>
  );
}
