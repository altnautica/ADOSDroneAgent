import { useTranslation } from "react-i18next";

import type { Tone } from "@ados/web-shared/tone.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

/** `fleetJoin` of `GET /api/status/full`: where a drone stands with the ground
 *  station it joins. Absent on a drone with neither a join file nor a fleet. */
export interface FleetJoin {
  state: "joining" | "joined" | "refused";
  /** What it waits for, why it was refused, or what is wrong while joined, in
   *  words for the operator. */
  reason: string | null;
  /** The fleet slot the ground station issued. */
  slot: number | null;
  gsDeviceId: string | null;
  ssid: string | null;
}

const TONE: Record<FleetJoin["state"], Tone | undefined> = { joining: "warn", joined: undefined, refused: "err" };

/** The drone's join as rows of the network card; nothing without one. */
export function FleetJoinRows({ join }: { join: FleetJoin | null | undefined }) {
  const { t } = useTranslation();
  if (!join) return null;
  return (
    <div className="border-t border-border/50" data-fleet-join={join.state}>
      <StatRow
        label={t("panels.network.join.title")}
        value={t(`panels.network.join.${join.state}`)}
        tone={TONE[join.state]}
        mono={false}
      />
      {join.slot !== null ? <StatRow label={t("panels.network.join.slot")} value={join.slot} /> : null}
      {join.gsDeviceId !== null ? <StatRow label={t("panels.network.join.station")} value={join.gsDeviceId} /> : null}
      {join.reason !== null ? (
        <p className={cn("pt-2 text-xs", join.state === "refused" ? "text-destructive" : "text-muted-foreground")}>{join.reason}</p>
      ) : null}
    </div>
  );
}
