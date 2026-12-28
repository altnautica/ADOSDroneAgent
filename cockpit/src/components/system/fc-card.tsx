// The flight controller on the System screen: vehicle, firmware, mode and arm
// state, GPS, battery, RC and the serial port, from the dashboard snapshot. An
// MSP flight controller (Betaflight/iNav) never sends a MAVLink heartbeat, so it
// is shown by its identity instead of as "no FC". A failed or late snapshot
// dashes the live values; the identity rows stay.

import { useTranslation } from "react-i18next";

import { mspVariantLabel } from "@ados/web-shared/api/fc-firmware.ts";
import type { DashboardSnapshot } from "@ados/web-shared/api/types.ts";
import { DASH, fmtNum, fmtPct, fmtVoltage } from "@ados/web-shared/format.ts";
import { fcView } from "@ados/web-shared/home-cards.ts";
import "@ados/web-shared/i18n.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

import { SystemCard } from "./system-card";

export function FcCard({
  snapshot,
  live,
  fcVariant,
}: {
  /** The last snapshot received, live or not. */
  snapshot: DashboardSnapshot | null;
  /** The snapshot is current. */
  live: boolean;
  fcVariant: string | null | undefined;
}) {
  const { t } = useTranslation();
  const fc = snapshot?.fc;
  const view = fcView(fc, snapshot != null, fcVariant);
  const port = fc?.fc_port ? `${fc.fc_port} @ ${fc.fc_baud ?? DASH}` : DASH;

  let body;
  if (view.kind === "connecting") {
    body = <p className="text-xs text-muted-foreground">{t("panels.fc.connecting")}</p>;
  } else if (view.kind === "msp") {
    body = (
      <>
        <StatRow label={t("panels.fc.firmware")} value={mspVariantLabel(view.variant)} mono={false} />
        <StatRow label={t("panels.fc.telemetry")} value={t("panels.fc.viaMsp")} mono={false} />
        {fc?.fc_port ? <StatRow label={t("panels.fc.port")} value={port} /> : null}
      </>
    );
  } else if (view.kind === "absent" || !fc) {
    body = (
      <p className="text-xs text-muted-foreground">
        {t("panels.fc.noFcConnected")}
        {fc?.fc_port ? ` · ${t("panels.fc.port")} ${fc.fc_port}` : ""}
      </p>
    );
  } else {
    const armed = fc.armed === true ? t("panels.fc.armed") : fc.armed === false ? t("panels.fc.disarmed") : t("panels.fc.armStateUnknown");
    body = (
      <>
        {view.waiting ? <StatRow label={t("panels.fc.telemetry")} value={t("panels.fc.waitingTelemetry")} tone="warn" mono={false} /> : null}
        <StatRow label={t("panels.fc.vehicle")} value={fc.vehicle || DASH} />
        <StatRow label={t("panels.fc.firmware")} value={fc.firmware || DASH} />
        <StatRow
          label={t("panels.fc.mode")}
          value={live ? `${(fc.mode || DASH).toUpperCase()} · ${armed}` : DASH}
          tone={live && fc.armed ? "warn" : undefined}
        />
        <StatRow
          label={t("panels.fc.gps")}
          value={
            live && fc.gps.satellites_visible != null
              ? t("panels.fc.gpsValue", { sats: fc.gps.satellites_visible, hdop: fmtNum(fc.gps.hdop, 1) })
              : DASH
          }
        />
        <StatRow
          label={t("panels.fc.battery")}
          value={live && fc.battery.voltage != null ? `${fmtVoltage(fc.battery.voltage)} · ${fmtPct(fc.battery.remaining)}` : DASH}
        />
        <StatRow label={t("panels.fc.rc")} value={live ? fmtPct(fc.rc) : DASH} />
        <StatRow label={t("panels.fc.port")} value={port} />
      </>
    );
  }

  return (
    <SystemCard title={t("panels.fc.title")}>
      {fc?.system_id_note ? (
        <p role="status" className="pb-2 text-xs text-warn">
          {fc.system_id_note}
        </p>
      ) : null}
      {body}
    </SystemCard>
  );
}
