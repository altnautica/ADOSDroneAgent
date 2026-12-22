import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useResource } from "@/hooks/use-resource";
import {
  CLOCK_PATH,
  SENSORS_PATH,
  formatSigma,
  parseRigFile,
  putRig,
  type ClockStatus,
  type SensorsStatus,
} from "@ados/web-shared/api/sensors.ts";
import { toast } from "@ados/web-shared/api/toast.ts";
import { ApiError, errorDetail } from "@ados/web-shared/api-fetch.ts";
import { fmtNum } from "@ados/web-shared/format.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

function HubCard({ sensors }: { sensors: SensorsStatus | undefined }) {
  const { t } = useTranslation();
  const hub = sensors?.hub ?? null;
  return (
    <Card>
      <CardHeader>
        <CardTitle>{t("settings.sensors.hubTitle")}</CardTitle>
      </CardHeader>
      <CardContent className="text-sm">
        {!hub ? (
          <p className="text-muted-foreground">{t("sensors.notConfigured")}</p>
        ) : (
          <div>
            <StatRow label={t("settings.sensors.transport")} value={hub.transport} />
            <StatRow
              label={t("settings.sensors.status")}
              value={
                <Badge variant={hub.connected ? "success" : "error"}>
                  {hub.connected ? t("sensors.connected") : t("sensors.disconnected")}
                </Badge>
              }
              mono={false}
            />
            <StatRow label={t("settings.sensors.firmware")} value={hub.fw ?? t("common.dash")} />
            <StatRow label={t("settings.sensors.board")} value={hub.board ?? t("common.dash")} />
            <StatRow label={t("settings.sensors.errors")} value={t("settings.sensors.errorsValue", { crc: hub.crc_errors, dropped: hub.dropped })} />
          </div>
        )}
      </CardContent>
    </Card>
  );
}

function RigCard({ sensors }: { sensors: SensorsStatus | undefined }) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const [rig, setRig] = useState<Record<string, unknown> | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [asking, setAsking] = useState(false);

  async function pick(file: File | undefined) {
    setRig(null);
    setError(null);
    if (!file) return;
    const parsed = parseRigFile(await file.text());
    if (parsed.ok) setRig(parsed.rig);
    else setError(parsed.reason === "parse" ? t("settings.sensors.rigParse", { detail: parsed.detail }) : t("settings.sensors.rigShape"));
  }

  async function upload() {
    if (!rig) return;
    setBusy(true);
    setError(null);
    try {
      const res = await putRig(rig);
      toast.ok(t("settings.sensors.rigSaved", { rig: res.rig_id, calib: res.calib_version }));
      setRig(null);
      await qc.invalidateQueries({ queryKey: ["sensors"] });
    } catch (err) {
      setError(
        err instanceof ApiError
          ? t("settings.sensors.rigRejected", { code: err.code ?? err.status, detail: errorDetail(err.body, err.message) })
          : String(err),
      );
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle>{t("settings.sensors.rigTitle")}</CardTitle>
      </CardHeader>
      <CardContent className="space-y-3 text-sm">
        <div className="font-mono text-xs">
          {t("settings.sensors.rigCurrent", {
            rig: sensors?.rig_id ?? t("common.dash"),
            calib: sensors?.calib_version ?? t("common.dash"),
          })}
        </div>
        <div className="flex flex-wrap items-end gap-3">
          <div className="space-y-1">
            <Label htmlFor="rig-file">{t("settings.sensors.rigFile")}</Label>
            <Input id="rig-file" type="file" accept="application/json,.json" onChange={(e) => pick(e.target.files?.[0])} />
          </div>
          <Button size="sm" disabled={busy || !rig} onClick={() => setAsking(true)}>
            {t("settings.sensors.rigUpload")}
          </Button>
        </div>
        {error && (
          <p className="text-xs text-destructive" role="alert">
            {error}
          </p>
        )}
        <ConfirmDialog
          open={asking}
          onOpenChange={setAsking}
          title={t("settings.sensors.rigConfirmTitle")}
          description={t("settings.sensors.rigConfirmBody")}
          confirmLabel={t("settings.sensors.rigUpload")}
          destructive
          onConfirm={upload}
        />
      </CardContent>
    </Card>
  );
}

function ClockCard() {
  const { t } = useTranslation();
  const clock = useResource<ClockStatus>("clock", CLOCK_PATH, 5_000);
  const c = clock.data;
  return (
    <Card>
      <CardHeader>
        <CardTitle>{t("settings.sensors.clockTitle")}</CardTitle>
      </CardHeader>
      <CardContent className="text-sm">
        {clock.isError ? (
          <ReadErrorCard message={t("sensors.loadFailed")} onRetry={() => void clock.refetch()} />
        ) : clock.isLoading ? (
          <p className="text-muted-foreground">{t("common.loading")}</p>
        ) : !c?.present ? (
          <p className="text-muted-foreground">{t("sensors.notConfigured")}</p>
        ) : (
          <div className="overflow-x-auto">
          <table className="w-full min-w-[26rem] text-left text-xs">
            <thead className="text-muted-foreground">
              <tr>
                <th className="py-1">{t("settings.sensors.col.id")}</th>
                <th>{t("settings.sensors.col.kind")}</th>
                <th>{t("settings.sensors.col.locked")}</th>
                <th>{t("settings.sensors.col.offset")}</th>
                <th>{t("settings.sensors.col.skew")}</th>
                <th>{t("settings.sensors.col.sigma")}</th>
              </tr>
            </thead>
            <tbody className="font-mono">
              {c.sources.map((s) => (
                <tr key={s.id}>
                  <td className="py-1">{s.id}</td>
                  <td>{s.kind}</td>
                  <td>
                    <Badge variant={s.locked ? "success" : "neutral"}>
                      {s.locked ? t("sensors.locked") : t("sensors.unlocked")}
                    </Badge>
                  </td>
                  <td>{`${s.offset_ns < 0 ? "-" : ""}${formatSigma(Math.abs(s.offset_ns))}`}</td>
                  <td>{t("settings.sensors.ppm", { ppm: fmtNum(s.skew_ppm, 1) })}</td>
                  <td>{formatSigma(s.sigma_ns)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          </div>
        )}
      </CardContent>
    </Card>
  );
}

export function SensorsSettings() {
  const { t } = useTranslation();
  const sensors = useResource<SensorsStatus>("sensors", SENSORS_PATH, 5_000);
  return (
    <CardGrid>
      {/* A failed or pending read is never "not configured". */}
      {sensors.isError ? (
        <ReadErrorCard message={t("sensors.loadFailed")} onRetry={() => void sensors.refetch()} />
      ) : sensors.isLoading ? (
        <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
      ) : (
        <HubCard sensors={sensors.data} />
      )}
      {/* Mounted whatever the poll says, so a chosen file survives a failed read. */}
      <RigCard sensors={sensors.isError ? undefined : sensors.data} />
      <ClockCard />
    </CardGrid>
  );
}
