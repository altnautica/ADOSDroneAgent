// A MAVLink vehicle's live readings from `GET /api/telemetry`: state,
// attitude, battery, GPS, the outputs it drives and RC input. Every field is absent or null until the
// flight controller reports it, and reads as a dash. The caller passes nothing
// once the read is no longer live.

import { useTranslation } from "react-i18next";

import { mavFixWord, mavHdop } from "../api/mav-gps";
import { DASH, fmtNum, fmtPct, fmtVoltage } from "../format";
import "../i18n";
import { CardGrid } from "../ui/card-grid";
import { AttitudeIndicator } from "../ui/instruments/attitude-indicator";
import { BatteryGauge } from "../ui/instruments/battery-gauge";
import { StatRow } from "../ui/stat-row";
import { currentOutputs, type ServoPortReading } from "./channels";
import { ChannelCard, InstrumentCard, ReadingCard } from "./reading-card";

export interface MavlinkReading {
  armed?: boolean | null;
  mode?: string | null;
  /** Radians. */
  attitude?: { roll?: number | null; pitch?: number | null; yaw?: number | null } | null;
  battery?: { voltage?: number | null; current?: number | null; remaining?: number | null } | null;
  gps?: { fix_type?: number | null; satellites?: number | null; eph?: number | null } | null;
  position?: { lat?: number | null; lon?: number | null; alt_rel?: number | null } | null;
  /** RC input pulse widths, channel 1 first; 0 is an absent channel. */
  rc?: { channels?: readonly number[] | null } | null;
  /** Servo and motor outputs, one entry per port; empty until reported, absent
   *  for a vehicle seen through a ground station. */
  servo_outputs?: readonly ServoPortReading[] | null;
}

const toDeg = (rad: number | null | undefined) => (rad == null ? null : (rad * 180) / Math.PI);
const deg = (v: number | null) => (v === null ? DASH : `${fmtNum(v, 1)}°`);

export function MavlinkReadings({ reading: v }: { reading: MavlinkReading | null | undefined }) {
  const { t } = useTranslation();
  const roll = toDeg(v?.attitude?.roll);
  const pitch = toDeg(v?.attitude?.pitch);
  const voltage = fmtVoltage(v?.battery?.voltage ?? null);
  const lat = v?.position?.lat;
  const lon = v?.position?.lon;
  const fix = mavFixWord(v?.gps?.fix_type);
  const ports = v?.servo_outputs ?? [];
  const outputLabel = (n: number) => t("telemetry.sensors.output", { n });
  return (
    <CardGrid>
      <InstrumentCard
        title={t("telemetry.sensors.attitude")}
        instrument={<AttitudeIndicator rollDeg={roll} pitchDeg={pitch} label={t("telemetry.sensors.attitude")} className="h-32 w-32" />}
      >
        <StatRow label={t("telemetry.sensors.roll")} value={deg(roll)} />
        <StatRow label={t("telemetry.sensors.pitch")} value={deg(pitch)} />
        <StatRow label={t("telemetry.sensors.yaw")} value={deg(toDeg(v?.attitude?.yaw))} />
      </InstrumentCard>
      <InstrumentCard
        title={t("telemetry.sensors.battery")}
        instrument={<BatteryGauge remainingPct={v?.battery?.remaining} voltage={voltage} label={t("telemetry.sensors.battery")} className="w-32" />}
      >
        <StatRow label={t("telemetry.sensors.voltage")} value={voltage} />
        <StatRow
          label={t("telemetry.sensors.current")}
          value={v?.battery?.current != null ? t("cockpit.fc.amps", { v: fmtNum(v.battery.current, 2) }) : DASH}
        />
        <StatRow label={t("telemetry.sensors.remaining")} value={fmtPct(v?.battery?.remaining ?? null)} />
      </InstrumentCard>
      <ReadingCard title={t("telemetry.sensors.state")}>
        <StatRow label={t("telemetry.sensors.mode")} value={v?.mode ?? DASH} />
        <StatRow
          label={t("telemetry.sensors.armed")}
          value={v?.armed === true ? t("telemetry.sensors.armedValue") : v?.armed === false ? t("telemetry.sensors.disarmedValue") : DASH}
          tone={v?.armed === true ? "warn" : undefined}
          mono={false}
        />
      </ReadingCard>
      <ReadingCard title={t("telemetry.sensors.gps")}>
        <StatRow label={t("telemetry.sensors.fixType")} value={fix ? t(`cockpit.gnss.fixLabel.${fix}`) : DASH} mono={false} />
        <StatRow label={t("telemetry.sensors.sats")} value={v?.gps?.satellites ?? DASH} />
        <StatRow label={t("telemetry.sensors.hdop")} value={fmtNum(mavHdop(v?.gps?.eph), 2)} />
        <StatRow
          label={t("telemetry.sensors.position")}
          value={lat != null && lon != null ? `${fmtNum(lat, 5)}, ${fmtNum(lon, 5)}` : DASH}
        />
        <StatRow
          label={t("telemetry.sensors.altRel")}
          value={v?.position?.alt_rel != null ? t("cockpit.fc.meters", { v: fmtNum(v.position.alt_rel, 1) }) : DASH}
        />
      </ReadingCard>
      {ports.length === 0 ? (
        <ChannelCard
          title={t("telemetry.sensors.outputs")}
          values={null}
          channelLabel={outputLabel}
          empty={t("telemetry.sensors.outputsNone")}
        />
      ) : (
        ports.map((p) => (
          <ChannelCard
            key={p.port}
            title={p.port === 0 ? t("telemetry.sensors.outputs") : t("telemetry.sensors.outputsPort", { port: p.port + 1 })}
            values={currentOutputs(p)}
            channelLabel={outputLabel}
            empty={t("telemetry.sensors.outputsNone")}
          />
        ))
      )}
      <ChannelCard
        title={t("telemetry.sensors.rcInput")}
        values={v?.rc?.channels}
        channelLabel={(n) => t("fc.msp.channel", { n })}
        empty={t("telemetry.sensors.rcNone")}
      />
    </CardGrid>
  );
}
