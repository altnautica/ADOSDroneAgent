// The radio's fleet and channel settings: the fleet the node belongs to, the
// slot its ground station gave it, and the band automatic hopping works in.

import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfigNumberField, ConfigSelectField, ConfigToggle } from "@/components/settings/config-fields";
import { SettingHead } from "@/components/settings/setting-head";
import { useConfig } from "@/hooks/use-config";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { DASH } from "@ados/web-shared/format.ts";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

const BANDS = [
  ["u-nii-1", "settings.radio.bandLow"],
  ["u-nii-3", "settings.radio.bandHigh"],
  ["all", "settings.radio.bandAll"],
] as const;

export function RadioSettingsCard() {
  const { t } = useTranslation();
  const config = useConfig();
  const { profile } = useNodeIdentity();
  const wfb = config.data?.video?.wfb;
  const slot = wfb?.fleet_slot;
  // Slot 0 is the ground station's own; on a drone it means none was issued.
  const unassigned = slot === 0 && profile === "drone";

  return (
    <Card>
      <CardContent className="space-y-4 pt-4">
        <SettingHead title={t("settings.radio.title")} />
        {config.isError ? (
          <ReadErrorCard message={t("settings.radio.readFailed")} onRetry={() => void config.refetch()} />
        ) : !wfb ? (
          <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
        ) : (
          <>
            <ConfigNumberField
              configKey="video.wfb.fleet_id"
              id="radio-fleet-id"
              label={t("settings.radio.fleetId")}
              hint={t("settings.radio.fleetIdHint")}
              value={wfb.fleet_id}
              min={1}
              confirm={{
                title: t("settings.radio.fleetIdConfirmTitle"),
                description: t("settings.radio.fleetIdConfirmBody"),
                confirmLabel: t("settings.radio.fleetIdConfirm"),
              }}
            />
            <StatRow
              label={t("settings.radio.slot")}
              hint={t("settings.radio.slotHint")}
              value={slot == null ? DASH : unassigned ? t("settings.radio.slotUnassigned") : slot === 0 ? t("settings.radio.slotGround") : slot}
              tone={unassigned ? "warn" : undefined}
            />
            <ConfigSelectField
              configKey="video.wfb.band"
              id="radio-band"
              label={t("settings.radio.band")}
              hint={t("settings.radio.bandHint")}
              value={wfb.band}
              options={BANDS.map(([value, key]) => ({ value, label: t(key) }))}
              confirm={{
                title: t("settings.radio.bandConfirmTitle"),
                description: t("settings.radio.bandConfirmBody"),
                confirmLabel: t("settings.radio.bandConfirm"),
              }}
            />
            <ConfigToggle
              configKey="video.wfb.auto_hop_enabled"
              label={t("settings.radio.autoHop")}
              hint={t("settings.radio.autoHopHint")}
              value={wfb.auto_hop_enabled}
            />
          </>
        )}
      </CardContent>
    </Card>
  );
}
