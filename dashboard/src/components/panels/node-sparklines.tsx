// The last minute of four readings along the top of Home, picked by what the
// node has. Each headline is its source's current value, dashed once the source
// has gone; a dead source's trace scrolls out of the window.

import type { ParseKeys } from "i18next";
import { useTranslation } from "react-i18next";

import { HEARTBEAT_POLL_MS, useHeartbeat } from "@/hooks/use-heartbeat";
import { useNow } from "@/hooks/use-now";
import { SNAPSHOT_POLL_MS, useSnapshot } from "@/hooks/use-snapshot";
import type { AgentHeartbeat, DashboardSnapshot, Profile } from "@ados/web-shared/api/types.ts";
import { DASH, fmtNum } from "@ados/web-shared/format.ts";
import type { Tone } from "@ados/web-shared/tone.ts";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { meterTone } from "@ados/web-shared/ui/meter-tone.ts";
import { SparkStat } from "@ados/web-shared/ui/sparkline.tsx";
import { useTimeSeries } from "@ados/web-shared/use-time-series.ts";

interface Metric {
  labelKey: ParseKeys;
  unit: string;
  digits: number;
  read: (snap: DashboardSnapshot | undefined, hb: AgentHeartbeat | undefined) => number | null | undefined;
  source: "snapshot" | "heartbeat";
  tone?: (v: number) => Tone | undefined;
}

const hot = (warn: number, err: number) => (v: number) => {
  const tone = meterTone(v, warn, err);
  return tone === "ok" ? undefined : tone;
};

const METRICS = {
  battery: { labelKey: "panels.sparklines.battery", unit: "V", digits: 2, source: "snapshot", read: (s) => s?.fc?.battery?.voltage },
  rc: { labelKey: "panels.sparklines.rcRssi", unit: "%", digits: 0, source: "snapshot", read: (s) => s?.fc?.rc },
  bitrate: { labelKey: "panels.sparklines.bitrate", unit: "kbps", digits: 0, source: "snapshot", read: (s) => s?.video?.bitrate_kbps },
  cpu: { labelKey: "panels.sparklines.cpu", unit: "%", digits: 0, source: "heartbeat", read: (_, h) => h?.health?.cpu_percent, tone: hot(75, 90) },
  memory: { labelKey: "diagnostics.metrics.memory", unit: "%", digits: 0, source: "heartbeat", read: (_, h) => h?.health?.memory_percent, tone: hot(75, 90) },
  disk: { labelKey: "diagnostics.metrics.disk", unit: "%", digits: 0, source: "heartbeat", read: (_, h) => h?.health?.disk_percent, tone: hot(80, 92) },
  temperature: { labelKey: "diagnostics.metrics.temp", unit: "°C", digits: 0, source: "heartbeat", read: (_, h) => h?.health?.temperature, tone: hot(65, 80) },
} satisfies Record<string, Metric>;

type MetricId = keyof typeof METRICS;

const FLIGHT: readonly MetricId[] = ["battery", "rc", "bitrate", "cpu"];
const CAMERA: readonly MetricId[] = ["bitrate", "cpu", "memory", "temperature"];
const COMPUTER: readonly MetricId[] = ["cpu", "memory", "disk", "temperature"];

function metricsFor(profile: Profile): readonly MetricId[] {
  if (profile === "drone" || profile === "ground_station") return FLIGHT;
  return profile === "visor" ? CAMERA : COMPUTER;
}

function MetricStat({ metric }: { metric: Metric }) {
  const { t } = useTranslation();
  const snap = useSnapshot();
  const hb = useHeartbeat();
  const now = useNow();
  const readAt = metric.source === "snapshot" ? snap.dataUpdatedAt : hb.dataUpdatedAt;
  const points = useTimeSeries(readAt, metric.read(snap.data, hb.data));
  const value = metric.read(liveData(snap, SNAPSHOT_POLL_MS, now), liveData(hb, HEARTBEAT_POLL_MS, now)) ?? null;
  return (
    <SparkStat
      label={t(metric.labelKey)}
      unit={metric.unit}
      value={value === null ? DASH : fmtNum(value, metric.digits)}
      span={t("panels.sparklines.last60s")}
      points={points}
      nowMs={now}
      tone={value === null ? "muted" : (metric.tone?.(value) ?? "accent")}
    />
  );
}

export function NodeSparklines({ profile }: { profile: Profile }) {
  return (
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
      {metricsFor(profile).map((id) => (
        <MetricStat key={id} metric={METRICS[id]} />
      ))}
    </div>
  );
}
