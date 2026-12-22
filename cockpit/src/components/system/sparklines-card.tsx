// The last minute of battery voltage, RC RSSI, video bitrate and CPU on the
// System screen. Each headline is the source's current value (a dash once the
// source is gone); a dead source's trace scrolls out of the window, so a
// dropped FC or stream never leaves a stale reading looking live.

import { useTranslation } from "react-i18next";

import type { AgentHeartbeat, DashboardSnapshot } from "@ados/web-shared/api/types.ts";
import { DASH, fmtNum } from "@ados/web-shared/format.ts";
import "@ados/web-shared/i18n.ts";
import { SparkStat, type SparkStatProps } from "@ados/web-shared/ui/sparkline.tsx";
import type { Resource } from "@ados/web-shared/use-resource.ts";
import { useTimeSeries } from "@ados/web-shared/use-time-series.ts";

type Read<T> = Pick<Resource<T>, "data" | "dataUpdatedAt">;

function Spark({
  readAt,
  sample,
  current,
  digits,
  ...rest
}: {
  /** When `sample` was read. */
  readAt: number;
  sample: number | null | undefined;
  /** The reading while its source is live. */
  current: number | null | undefined;
  digits: number;
} & Pick<SparkStatProps, "label" | "unit" | "nowMs" | "tone">) {
  const { t } = useTranslation();
  const points = useTimeSeries(readAt, sample);
  return <SparkStat points={points} value={current == null ? DASH : fmtNum(current, digits)} span={t("panels.sparklines.last60s")} {...rest} />;
}

export function SparklinesCard({
  snapshot,
  heartbeat,
  liveSnapshot,
  liveHeartbeat,
  nowMs,
}: {
  snapshot: Read<DashboardSnapshot>;
  heartbeat: Read<AgentHeartbeat>;
  /** The same reads while live, else null. */
  liveSnapshot: DashboardSnapshot | null;
  liveHeartbeat: AgentHeartbeat | null;
  nowMs: number;
}) {
  const { t } = useTranslation();
  const snapAt = snapshot.dataUpdatedAt;
  const cpu = liveHeartbeat?.health?.cpu_percent;
  return (
    <div className="grid grid-cols-2 gap-[0.6rem] landscape:grid-cols-4">
      <Spark label={t("panels.sparklines.battery")} unit="V" digits={2} readAt={snapAt} sample={snapshot.data?.fc?.battery?.voltage} current={liveSnapshot?.fc?.battery?.voltage} nowMs={nowMs} />
      <Spark label={t("panels.sparklines.rcRssi")} unit="%" digits={0} readAt={snapAt} sample={snapshot.data?.fc?.rc} current={liveSnapshot?.fc?.rc} nowMs={nowMs} />
      <Spark label={t("panels.sparklines.bitrate")} unit="kbps" digits={0} readAt={snapAt} sample={snapshot.data?.video?.bitrate_kbps} current={liveSnapshot?.video?.bitrate_kbps} nowMs={nowMs} />
      <Spark
        label={t("panels.sparklines.cpu")}
        unit="%"
        digits={0}
        readAt={heartbeat.dataUpdatedAt}
        sample={heartbeat.data?.health?.cpu_percent}
        current={cpu}
        nowMs={nowMs}
        tone={cpu != null && cpu > 80 ? "err" : "accent"}
      />
    </div>
  );
}
