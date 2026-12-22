import { useTranslation } from "react-i18next";

import { BatteryPackCard } from "@/components/battery/battery-pack-card";
import {
  ConfigNumberField,
  ConfigToggle,
} from "@/components/settings/config-fields";
import { SettingHead } from "@/components/settings/setting-head";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";
import { useBatteryHealth } from "@/hooks/use-battery-health";
import { useConfig } from "@/hooks/use-config";
import { THRESHOLD_FIELDS } from "@ados/web-shared/settings/battery.ts";

function LiveSection() {
  const { t } = useTranslation();
  const health = useBatteryHealth();

  if (health.isLoading) {
    return <p className="text-xs text-muted-foreground">{t("settingsMore.battery.readingState")}</p>;
  }
  if (health.isError || !health.data) {
    return (
      <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
        {t("settingsMore.battery.healthReadError")}
      </div>
    );
  }
  const { enabled, stale, packs } = health.data;
  if (!enabled) {
    return (
      <Card>
        <CardContent className="pt-4 text-sm text-muted-foreground">
          {t("settingsMore.battery.monitoringOff")}
        </CardContent>
      </Card>
    );
  }
  return (
    <>
      {stale && (
        <div className="card-grid-full rounded-md border border-warn/40 bg-warn/5 px-3 py-2 text-xs text-warn">
          {t("settingsMore.battery.stale")}
        </div>
      )}
      {packs.length === 0 ? (
        <Card>
          <CardContent className="pt-4 text-sm text-muted-foreground">
            {t("settingsMore.battery.noPacks")}
          </CardContent>
        </Card>
      ) : (
        packs.map((p) => <BatteryPackCard key={p.id} pack={p} />)
      )}
    </>
  );
}

function ThresholdSection() {
  const { t } = useTranslation();
  const config = useConfig();

  if (config.isLoading) {
    return <p className="text-xs text-muted-foreground">{t("settingsMore.security.readingConfig")}</p>;
  }
  if (config.isError) {
    return (
      <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
        {t("settingsMore.battery.configReadError")}
      </div>
    );
  }
  const battery = config.data?.battery;
  if (!battery) {
    return (
      <Card>
        <CardContent className="pt-4 text-sm text-muted-foreground">
          {t("settingsMore.battery.thresholdsUnavailable")}
        </CardContent>
      </Card>
    );
  }

  return (
    <Card>
      <CardContent className="pt-4 space-y-5">
        <ConfigToggle
          configKey="battery.enabled"
          label={t("settingsMore.battery.monitoringLabel")}
          hint={t("settingsMore.battery.monitoringHint")}
          value={battery.enabled}
        />
        <SettingHead title={t("settingsMore.battery.thresholds")} help={t("settingsMore.battery.orderNote")} />
        {THRESHOLD_FIELDS.map((f) => {
          // Critical stays below low: each narrows the schema bound by the
          // other's saved value, so a refused pair never reaches the agent.
          const min =
            f.key === "low_cell_mv" && typeof battery.critical_cell_mv === "number"
              ? battery.critical_cell_mv + 1
              : undefined;
          const max =
            f.key === "critical_cell_mv" && typeof battery.low_cell_mv === "number"
              ? battery.low_cell_mv - 1
              : undefined;
          return (
            <div key={f.key} className="border-t border-border pt-5">
              <ConfigNumberField
                configKey={`battery.${f.key}`}
                id={`battery-${f.key}`}
                label={t(f.labelKey)}
                hint={t(f.hintKey)}
                value={battery[f.key]}
                min={min}
                max={max}
              />
            </div>
          );
        })}
      </CardContent>
    </Card>
  );
}

export function BatterySettings() {
  return (
    <CardGrid>
      <LiveSection />
      <ThresholdSection />
    </CardGrid>
  );
}
