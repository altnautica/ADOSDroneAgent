// A Betaflight or iNav flight controller's live readings, polled over MSP. The
// first line names the link's state, never "live" before a frame has arrived;
// once the link is stale, closed or failed, every reading is a dash.

import { useTranslation } from "react-i18next";

import type { MspVariant } from "../api/fc-firmware";
import type { MspTelemetrySnapshot } from "../api/msp/msp-telemetry-poller";
import { gpsFixLabel } from "../api/msp/telemetry-decoders";
import { DASH, fmtNum, fmtPct, fmtRelativeTime, fmtVoltage } from "../format";
import { toNodeMs } from "../node-clock";
import "../i18n";
import type { Tone } from "../tone";
import { CardGrid } from "../ui/card-grid";
import { cn } from "../ui/cn";
import { AttitudeIndicator } from "../ui/instruments/attitude-indicator";
import { BatteryGauge } from "../ui/instruments/battery-gauge";
import { StatRow } from "../ui/stat-row";
import { ChannelCard, InstrumentCard, ReadingCard } from "./reading-card";

const LINE_TONE: Record<Tone, string> = {
  ok: "text-ok",
  warn: "text-warn",
  err: "text-destructive",
  muted: "text-muted-foreground",
};

const FW_LABEL: Record<MspVariant, string> = { betaflight: "Betaflight", inav: "iNav" };

/** RSSI is a raw 0 to 1023 MSP value. */
const rssiPercent = (rssi: number) => Math.max(0, Math.min(100, (rssi / 1023) * 100));

function LinkLine({ snap, firmware, stale }: { snap: MspTelemetrySnapshot | null; firmware: MspVariant; stale: boolean }) {
  const { t } = useTranslation();
  const fw = FW_LABEL[firmware];
  let text: string;
  let tone: Tone = "muted";
  if (!snap || snap.linkState === "connecting") text = t("fc.msp.connecting", { fw });
  else if (snap.linkState === "error") {
    text = snap.error ? t("fc.msp.linkErrorDetail", { error: snap.error }) : t("fc.msp.linkError");
    tone = "err";
  } else if (snap.linkState === "closed") {
    text = t("fc.msp.linkClosed");
    tone = "warn";
  } else if (snap.lastFrameAt == null) text = t("fc.msp.waitingFirstFrame", { fw });
  else {
    text = t("fc.msp.live", { fw }) + (stale ? t("fc.msp.stale", { age: fmtRelativeTime(toNodeMs(snap.lastFrameAt)) }) : "");
    tone = stale ? "warn" : "ok";
  }
  return (
    <p role="status" className={cn("text-xs", LINE_TONE[tone])}>
      {text}
    </p>
  );
}

export function MspReadings({
  snap,
  firmware,
  stale,
}: {
  snap: MspTelemetrySnapshot | null;
  firmware: MspVariant;
  /** The last frame is too old to read as current. */
  stale: boolean;
}) {
  const { t } = useTranslation();
  const tel = snap?.linkState === "live" && !stale ? snap : null;
  const { attitude, analog, gps, altitude, status } = tel ?? {};
  const voltage = analog ? fmtVoltage(analog.voltage) : DASH;
  const dopKind = gps?.dopKind ?? (firmware === "betaflight" ? "pdop" : "hdop");
  return (
    <div className="space-y-3" data-live={tel !== null}>
      <LinkLine snap={snap} firmware={firmware} stale={stale} />
      <CardGrid>
        <InstrumentCard
          title={t("telemetry.sensors.attitude")}
          instrument={
            <AttitudeIndicator
              rollDeg={attitude?.roll ?? null}
              pitchDeg={attitude?.pitch ?? null}
              label={t("telemetry.sensors.attitude")}
              className="h-32 w-32"
            />
          }
        >
          <StatRow label={t("telemetry.sensors.roll")} value={attitude ? `${fmtNum(attitude.roll, 1)}°` : DASH} />
          <StatRow label={t("telemetry.sensors.pitch")} value={attitude ? `${fmtNum(attitude.pitch, 1)}°` : DASH} />
          <StatRow label={t("telemetry.sensors.yaw")} value={attitude ? `${fmtNum(attitude.yaw, 0)}°` : DASH} />
        </InstrumentCard>
        <InstrumentCard
          title={t("telemetry.sensors.battery")}
          // MSP reports no remaining charge, so the gauge shows the voltage only.
          instrument={<BatteryGauge remainingPct={null} voltage={voltage} label={t("telemetry.sensors.battery")} className="w-32" />}
        >
          <StatRow label={t("telemetry.sensors.voltage")} value={voltage} />
          <StatRow label={t("telemetry.sensors.current")} value={analog ? t("cockpit.fc.amps", { v: fmtNum(analog.amperage, 2) }) : DASH} />
          <StatRow label={t("fc.msp.drawn")} value={analog ? t("cockpit.msp.mah", { v: analog.mAhDrawn }) : DASH} />
          <StatRow label={t("fc.msp.rssi")} value={analog ? fmtPct(rssiPercent(analog.rssi)) : DASH} />
        </InstrumentCard>
        <ReadingCard title={t("telemetry.sensors.gps")}>
          <StatRow label={t("fc.msp.fix")} value={gps ? gpsFixLabel(gps.fixType, firmware) : DASH} mono={false} />
          <StatRow label={t("telemetry.sensors.sats")} value={gps ? gps.numSat : DASH} />
          <StatRow
            label={dopKind === "pdop" ? t("fc.msp.pdop") : t("telemetry.sensors.hdop")}
            value={gps?.dop != null ? fmtNum(gps.dop, 2) : DASH}
          />
          <StatRow
            label={t("telemetry.sensors.position")}
            value={gps && (gps.lat !== 0 || gps.lon !== 0) ? `${fmtNum(gps.lat, 5)}, ${fmtNum(gps.lon, 5)}` : DASH}
          />
          <StatRow label={t("fc.msp.speed")} value={gps ? t("cockpit.fc.mps", { v: fmtNum(gps.speed / 100, 1) }) : DASH} />
        </ReadingCard>
        <ReadingCard title={t("fc.msp.statusTitle")}>
          <StatRow
            label={t("telemetry.sensors.armed")}
            value={status ? t(status.armed ? "telemetry.sensors.armedValue" : "telemetry.sensors.disarmedValue") : DASH}
            tone={status?.armed ? "warn" : undefined}
            mono={false}
          />
          <StatRow label={t("fc.msp.cpuLoad")} value={status ? fmtPct(status.cpuLoad) : DASH} />
          <StatRow label={t("fc.msp.cycleTime")} value={status ? t("cockpit.msp.micros", { v: status.cycleTime }) : DASH} />
          <StatRow label={t("fc.msp.i2cErrors")} value={status ? status.i2cErrors : DASH} />
          {status?.hardwareFailure != null ? (
            <StatRow
              label={t("fc.msp.hardware")}
              value={t(status.hardwareFailure ? "fc.msp.fault" : "fc.msp.healthy")}
              tone={status.hardwareFailure ? "err" : undefined}
              mono={false}
            />
          ) : null}
        </ReadingCard>
        <ReadingCard title={t("fc.msp.altitudeTitle")}>
          <StatRow label={t("fc.msp.altitude")} value={altitude ? t("cockpit.fc.meters", { v: fmtNum(altitude.altitude, 1) }) : DASH} />
          <StatRow
            label={t("fc.msp.vario")}
            value={altitude?.vario != null ? t("cockpit.fc.mps", { v: fmtNum(altitude.vario / 100, 1) }) : DASH}
          />
        </ReadingCard>
        <ReadingCard title={t("telemetry.tabs.sensors")}>
          {tel?.sensors ? (
            <div className="flex flex-wrap gap-1.5">
              {tel.sensors.map((s) => (
                <span
                  key={s.labelKey}
                  className={cn("rounded-md bg-muted px-1.5 py-0.5 text-xs", s.present ? "text-foreground" : "text-muted-foreground")}
                >
                  {t(s.labelKey)}
                  {s.present ? "" : t("cockpit.msp.sensorAbsent")}
                </span>
              ))}
            </div>
          ) : (
            <p className="text-sm text-muted-foreground">{DASH}</p>
          )}
        </ReadingCard>
        <ChannelCard
          title={t("fc.msp.outputs")}
          values={tel?.motors}
          channelLabel={(n) => t("fc.msp.output", { n })}
          empty={DASH}
        />
        <ChannelCard
          title={t("fc.msp.rcChannels")}
          values={tel?.rc}
          channelLabel={(n) => t("fc.msp.channel", { n })}
          empty={DASH}
        />
      </CardGrid>
    </div>
  );
}
