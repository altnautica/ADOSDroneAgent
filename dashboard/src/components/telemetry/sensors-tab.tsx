import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import { useHeartbeat } from "@/hooks/use-heartbeat";
import { useMspTelemetry } from "@/hooks/use-msp-telemetry";
import { useNow } from "@/hooks/use-now";
import { useSnapshot } from "@/hooks/use-snapshot";
import { useVehicleTelemetry, VEHICLE_TELEMETRY_POLL_MS } from "@/hooks/use-vehicle-telemetry";
import { resolveFirmwareType, type MspVariant } from "@ados/web-shared/api/fc-firmware.ts";
import { MavlinkReadings } from "@ados/web-shared/telemetry/mavlink-readings.tsx";
import { MspReadings } from "@ados/web-shared/telemetry/msp-readings.tsx";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { liveData } from "@ados/web-shared/ui/freshness.ts";

export function SensorsTab() {
  // Route by FC family. A Betaflight/iNav FC speaks MSP: the agent decodes no
  // MSP telemetry (it is a byte-pipe), so the browser polls the FC directly over
  // the transparent proxy for live attitude/battery/GPS/RC/sensors. ArduPilot /
  // PX4 sensors come from the agent's MAVLink vehicle-state snapshot.
  const hb = useHeartbeat();
  const snap = useSnapshot();
  const firmwareType = resolveFirmwareType(hb.data?.fcFirmware, snap.data?.fc?.vehicle);
  if (firmwareType === "betaflight" || firmwareType === "inav") {
    return <MspSensors firmware={firmwareType} />;
  }
  return <MavlinkSensors />;
}

/** An MSP frame older than this is not a current reading. */
const MSP_STALE_MS = 3000;

function MspSensors({ firmware }: { firmware: MspVariant }) {
  const snap = useMspTelemetry(firmware);
  const now = useNow();
  return <MspReadings snap={snap} firmware={firmware} stale={snap?.lastFrameAt != null && now - snap.lastFrameAt > MSP_STALE_MS} />;
}

export function MavlinkSensors() {
  const { t } = useTranslation();
  const tel = useVehicleTelemetry();
  const now = useNow();
  // An agent that stopped answering has no current arm state, battery or
  // attitude: every field dashes and the page says the reading is stale.
  const v = liveData(tel, VEHICLE_TELEMETRY_POLL_MS, now);
  const stale = v === undefined && tel.data !== undefined;

  if (tel.isError && !tel.data) {
    return (
      <Card>
        <CardContent className="pt-5 pb-5 text-sm text-destructive">
          {t("telemetry.sensors.readFailed")}
        </CardContent>
      </Card>
    );
  }

  return (
    <div className="space-y-3" data-live={v !== undefined}>
      {stale ? (
        <div className="flex items-center gap-2 text-xs text-warn" role="status">
          <Badge variant="warning">{t("cockpit.stale")}</Badge>
          {t("telemetry.sensors.readFailed")}
        </div>
      ) : null}
      <MavlinkReadings reading={v} />
    </div>
  );
}
