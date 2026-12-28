import { Plane } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { useHeartbeat } from "@/hooks/use-heartbeat";
import { useNow } from "@/hooks/use-now";
import { SNAPSHOT_POLL_MS, useSnapshot } from "@/hooks/use-snapshot";
import { mspVariantLabel } from "@ados/web-shared/api/fc-firmware.ts";
import type { FcSnapshot } from "@ados/web-shared/api/types.ts";
import { DASH, fmtNum, fmtPct, fmtVoltage } from "@ados/web-shared/format.ts";
import { fcView } from "@ados/web-shared/home-cards.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { isLive } from "@ados/web-shared/ui/freshness.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

export function FcPanel() {
  const { t } = useTranslation();
  const snap = useSnapshot();
  const hb = useHeartbeat();
  const now = useNow();
  const fc = snap.data?.fc;
  // A Betaflight/iNav FC speaks MSP, never a MAVLink heartbeat, so it shows by
  // its identity here and its live values on the Sensors tab.
  const view = fcView(fc, snap.data !== undefined, hb.data?.fcVariant);

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Plane className="h-3.5 w-3.5" />
          {t("panels.fc.title")}
        </CardTitle>
      </CardHeader>
      {fc?.system_id_note ? (
        <CardContent className="pb-0 text-xs text-warn" role="status">
          {fc.system_id_note}
        </CardContent>
      ) : null}
      {view.kind === "mavlink" && fc ? (
        <MavlinkRows fc={fc} waiting={view.waiting} live={isLive(snap, SNAPSHOT_POLL_MS, now)} />
      ) : (
        <CardContent>
          {view.kind === "msp" ? (
            <>
              <StatRow label={t("panels.fc.firmware")} value={mspVariantLabel(view.variant)} mono={false} />
              <StatRow label={t("panels.fc.telemetry")} value={t("panels.fc.viaMsp")} mono={false} />
              {fc?.fc_port ? <StatRow label={t("panels.fc.port")} value={portText(fc)} /> : null}
            </>
          ) : view.kind === "connecting" ? (
            <p className="text-xs text-muted-foreground">{t("panels.fc.connecting")}</p>
          ) : (
            <p className="text-sm text-muted-foreground">
              {t("panels.fc.noFcConnected")}
              {fc?.fc_port ? (
                <Trans
                  i18nKey="panels.fc.notBound"
                  values={{ port: fc.fc_port }}
                  components={{ mono: <span className="font-mono" /> }}
                />
              ) : null}
            </p>
          )}
        </CardContent>
      )}
    </Card>
  );
}

function portText(fc: FcSnapshot): string {
  return fc.fc_port ? `${fc.fc_port} @ ${fc.fc_baud ?? DASH}` : DASH;
}

/** A failed or late read dashes the live values (mode, arm state, GPS,
 *  battery, RC) and dims the card; identity rows stay. */
function MavlinkRows({ fc, waiting, live }: { fc: FcSnapshot; waiting: boolean; live: boolean }) {
  const { t } = useTranslation();
  return (
    <CardContent className={cn(!live && "opacity-60")} data-live={live}>
      {waiting ? <p className="pb-2 text-xs text-warn">{t("panels.fc.waitingTelemetry")}</p> : null}
      <StatRow label={t("panels.fc.vehicle")} value={fc.vehicle || DASH} />
      <StatRow label={t("panels.fc.firmware")} value={fc.firmware || DASH} />
      <StatRow
        label={t("panels.fc.mode")}
        value={
          live ? (
            <span className="uppercase">
              {fc.mode || DASH}
              <span className={cn("ml-2", fc.armed === true ? "text-warn" : "text-muted-foreground")}>
                {fc.armed === true
                  ? t("panels.fc.armed")
                  : fc.armed === false
                    ? t("panels.fc.disarmed")
                    : t("panels.fc.armStateUnknown")}
              </span>
            </span>
          ) : (
            DASH
          )
        }
        mono={false}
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
        value={
          live && fc.battery.voltage != null
            ? `${fmtVoltage(fc.battery.voltage)} · ${fmtPct(fc.battery.remaining)}`
            : DASH
        }
      />
      <StatRow label={t("panels.fc.rc")} value={live ? fmtPct(fc.rc) : DASH} />
      <StatRow label={t("panels.fc.port")} value={portText(fc)} />
    </CardContent>
  );
}
