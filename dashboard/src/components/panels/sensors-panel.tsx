import { Activity } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge, type BadgeProps } from "@/components/ui/badge";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { useNow } from "@/hooks/use-now";
import { useResource } from "@/hooks/use-resource";
import {
  CLOCK_PATH,
  SENSORS_PATH,
  formatSigma,
  rateVerdict,
  type ClockStatus,
  type RateVerdict,
  type SensorsStatus,
} from "@ados/web-shared/api/sensors.ts";
import { fmtNum } from "@ados/web-shared/format.ts";
import { parseSensorsHealth } from "@ados/web-shared/hud/sensor-health.ts";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

import { SensorHealthView } from "./sensor-health-card";

const SENSORS_POLL_MS = 2_000;

const VERDICT_VARIANT: Record<RateVerdict, BadgeProps["variant"]> = {
  ok: "success",
  degraded: "warning",
  low: "error",
  none: "neutral",
};

export interface SensorsViewProps {
  sensors: SensorsStatus;
  clock: ClockStatus | null;
}

/** Hub, clock and GNSS summary, the navigation sensor health (flow, range,
 *  lidar, cameras), then the per-stream table (kind, role, source, rate vs
 *  expected, age, σ). */
export function SensorsView({ sensors, clock }: SensorsViewProps) {
  const { t } = useTranslation();
  // `health` is newer than the typed body; the parser validates it.
  const health = parseSensorsHealth("health" in sensors ? sensors.health : null);
  const healthView = health ? <SensorHealthView health={health} /> : null;
  if (!sensors.present) {
    return (
      <div className="space-y-4 text-sm">
        <p className="text-muted-foreground">{t("sensors.absent")}</p>
        {healthView}
      </div>
    );
  }
  const hub = sensors.hub;
  return (
    <div className="space-y-4 text-sm">
      {healthView}
      <div>
        <StatRow
          label={t("sensors.hub")}
          value={
            hub
              ? t("sensors.hubLine", {
                  state: hub.connected ? t("sensors.connected") : t("sensors.disconnected"),
                  transport: hub.transport,
                  crc: hub.crc_errors,
                  dropped: hub.dropped,
                })
              : t("sensors.notConfigured")
          }
        />
        <StatRow
          label={t("sensors.clock")}
          value={
            clock?.present
              ? t("sensors.clockLine", {
                  timebase: clock.timebase ?? "--",
                  state: clock.locked ? t("sensors.locked") : t("sensors.unlocked"),
                  sigma: formatSigma(clock.sigma_ns),
                })
              : t("sensors.notConfigured")
          }
        />
        <StatRow
          label={t("sensors.gnss")}
          value={
            sensors.gnss
              ? t("sensors.gnssLine", {
                  fix: sensors.gnss.fix,
                  sats: sensors.gnss.sats,
                  hdop: fmtNum(sensors.gnss.hdop, 1),
                  rtk: sensors.gnss.rtk,
                })
              : t("sensors.notConfigured")
          }
        />
      </div>
      <div className="overflow-x-auto">
        <table className="w-full min-w-[36rem] text-left text-xs">
          <thead className="text-muted-foreground">
            <tr>
              <th className="py-1">{t("sensors.col.id")}</th>
              <th>{t("sensors.col.kind")}</th>
              <th>{t("sensors.col.role")}</th>
              <th>{t("sensors.col.source")}</th>
              <th>{t("sensors.col.rate")}</th>
              <th>{t("sensors.col.age")}</th>
              <th>{t("sensors.col.sigma")}</th>
            </tr>
          </thead>
          <tbody className="font-mono">
            {sensors.sensors.map((s) => {
              const verdict = rateVerdict(s);
              return (
                <tr key={s.id}>
                  <td className="py-1">{s.id}</td>
                  <td>{s.kind}</td>
                  <td>{s.role}</td>
                  <td>{s.source}</td>
                  <td>
                    <span className="mr-2">
                      {s.expected_hz == null
                        ? t("sensors.rateOnly", { rate: fmtNum(s.rate_hz, 1) })
                        : t("sensors.rateVs", { rate: fmtNum(s.rate_hz, 1), expected: fmtNum(s.expected_hz, 1) })}
                    </span>
                    {verdict !== "none" && (
                      <Badge variant={VERDICT_VARIANT[verdict]}>{t(`sensors.verdict.${verdict}`)}</Badge>
                    )}
                  </td>
                  <td>{s.age_ms == null ? t("common.dash") : t("sensors.ageMs", { ms: fmtNum(s.age_ms, 0) })}</td>
                  <td>{formatSigma(s.sigma_ns)}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

export function SensorsPanel() {
  const { t } = useTranslation();
  const sensors = useResource<SensorsStatus>("sensors", SENSORS_PATH, SENSORS_POLL_MS);
  const clock = useResource<ClockStatus>("clock", CLOCK_PATH, SENSORS_POLL_MS);
  // Agent down: the last rates and ages are not shown as current.
  const now = useNow();
  const live = liveData(sensors, SENSORS_POLL_MS, now);
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Activity className="h-3.5 w-3.5" />
          {t("sensors.title")}
          {!live && sensors.data ? (
            <Badge variant="warning" className="ml-auto">
              {t("cockpit.stale")}
            </Badge>
          ) : null}
        </CardTitle>
      </CardHeader>
      <CardContent>
        {live ? (
          <SensorsView sensors={live} clock={liveData(clock, SENSORS_POLL_MS, now) ?? null} />
        ) : (
          <p className="text-sm text-muted-foreground">
            {sensors.isLoading ? t("common.loading") : t("sensors.loadFailed")}
          </p>
        )}
      </CardContent>
    </Card>
  );
}
