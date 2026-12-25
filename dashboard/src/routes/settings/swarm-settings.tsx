import { useMemo } from "react";
import { useTranslation } from "react-i18next";

import {
  ConfigEnumField,
  ConfigNumberField,
  ConfigToggle,
} from "@/components/settings/config-fields";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { SettingHead } from "@/components/settings/setting-head";
import { useConfig } from "@/hooks/use-config";
import {
  FORMATIONS,
  FORMATION_LABEL,
  SWARM_KEYS,
  SWARM_MODES,
  returnOrderOk,
  separationOrderOk,
  swarmModeLocked,
  type SwarmBlock,
} from "@ados/web-shared/settings/swarm.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

function SwarmSection() {
  const { t } = useTranslation();
  const config = useConfig();
  const formationOptions = useMemo(
    () =>
      FORMATIONS.map((value) => ({
        value,
        label: t(FORMATION_LABEL[value].labelKey),
        description: t(FORMATION_LABEL[value].descriptionKey),
      })),
    [t],
  );
  const swarm = config.data?.swarm as SwarmBlock | undefined;
  const experimentalMotion = swarm?.experimental_motion;
  const modeOptions = useMemo(
    () =>
      SWARM_MODES.map((value) => {
        const disabled = swarmModeLocked(value, experimentalMotion);
        return {
          value,
          label: t(`settingsMore.swarm.mode.${value}`),
          description: disabled ? specText("refusal.swarm_motion_locked") : t(`settingsMore.swarm.mode.${value}Desc`),
          disabled,
        };
      }),
    [t, experimentalMotion],
  );

  if (!swarm) {
    return (
      <Card>
        <CardContent className="pt-4 text-sm text-muted-foreground">
          {t("settingsMore.swarm.unavailable")}
        </CardContent>
      </Card>
    );
  }

  return (
    <CardGrid>
      <p className="card-grid-full text-xs text-muted-foreground">
        {t("settingsMore.swarm.configOnlyBanner")}
      </p>

      <Card>
        <CardContent className="pt-4">
          <ConfigToggle
            configKey="swarm.enabled"
            label={t("settingsMore.swarm.participationLabel")}
            hint={t("settingsMore.swarm.participationHint")}
            value={swarm.enabled}
          />
        </CardContent>
      </Card>

      <Card>
        <CardContent className="pt-4 space-y-5">
          <div className="space-y-2">
            <SettingHead title={t("settingsMore.swarm.mode.title")} help={t("settingsMore.swarm.mode.hint")} />
            <ConfigEnumField configKey="swarm.mode" value={swarm.mode} options={modeOptions} columns={3} />
          </div>
          <div className="border-t border-border pt-5 space-y-2">
            <SettingHead title={t("settingsMore.swarm.formationTitle")} help={t("settingsMore.swarm.formationHint")} />
            <ConfigEnumField
              configKey="swarm.default_formation"
              value={swarm.default_formation}
              options={formationOptions}
            />
          </div>
          <div className="border-t border-border pt-5">
            <ConfigNumberField
              configKey="swarm.default_spacing"
              id="swarm-spacing"
              label={t("settingsMore.swarm.spacingLabel")}
              hint={t("settingsMore.swarm.spacingHint")}
              value={swarm.default_spacing}
            />
          </div>
        </CardContent>
      </Card>

      <SeparationCard swarm={swarm} />
      <ReturnHeightsCard swarm={swarm} />
      <FlockCard swarm={swarm} />
    </CardGrid>
  );
}

/** The safety layer: the distance to move away stays above the distance to
 *  climb. */
function SeparationCard({ swarm }: { swarm: SwarmBlock }) {
  const { t } = useTranslation();
  const radius = swarm.separation?.radius_m;
  const hard = swarm.separation?.hard_m;
  const orderError = t("settingsMore.swarm.separation.order");
  return (
    <Card>
      <CardContent className="pt-4 space-y-5">
        <SettingHead title={t("settingsMore.swarm.separation.title")} />
        <ConfigNumberField
          configKey="swarm.separation.radius_m"
          id="swarm-sep-radius"
          label={t("settingsMore.swarm.separation.radiusLabel")}
          hint={t("settingsMore.swarm.separation.radiusHint")}
          value={radius}
          check={(n) => (separationOrderOk(n, hard) ? null : orderError)}
        />
        <ConfigNumberField
          configKey="swarm.separation.hard_m"
          id="swarm-sep-hard"
          label={t("settingsMore.swarm.separation.hardLabel")}
          hint={t("settingsMore.swarm.separation.hardHint")}
          value={hard}
          check={(n) => (separationOrderOk(radius, n) ? null : orderError)}
        />
      </CardContent>
    </Card>
  );
}

/** The return height each slot gets; the highest is never below the first. */
function ReturnHeightsCard({ swarm }: { swarm: SwarmBlock }) {
  const { t } = useTranslation();
  const { base_m: base, step_m: step, max_m: max } = swarm.return_heights ?? {};
  const orderError = t("settingsMore.swarm.returnHeights.order");
  return (
    <Card>
      <CardContent className="pt-4 space-y-5">
        <SettingHead title={t("settingsMore.swarm.returnHeights.title")} help={t("settingsMore.swarm.returnHeights.hint")} />
        <ConfigNumberField
          configKey={SWARM_KEYS.returnBase}
          id="swarm-return-base"
          label={t("settingsMore.swarm.returnHeights.baseLabel")}
          value={base}
          check={(n) => (returnOrderOk(n, max) ? null : orderError)}
        />
        <ConfigNumberField
          configKey={SWARM_KEYS.returnStep}
          id="swarm-return-step"
          label={t("settingsMore.swarm.returnHeights.stepLabel")}
          value={step}
        />
        <ConfigNumberField
          configKey={SWARM_KEYS.returnMax}
          id="swarm-return-max"
          label={t("settingsMore.swarm.returnHeights.maxLabel")}
          value={max}
          check={(n) => (returnOrderOk(base, n) ? null : orderError)}
        />
      </CardContent>
    </Card>
  );
}

/** The flocking law's gains (integer percent) and neighbourhood. */
function FlockCard({ swarm }: { swarm: SwarmBlock }) {
  const { t } = useTranslation();
  const f = swarm.flock ?? {};
  const gains = [
    ["cohesion", f.cohesion],
    ["alignment", f.alignment],
    ["separation_gain", f.separation_gain],
  ] as const;
  return (
    <Card>
      <CardContent className="pt-4">
        <details>
          <summary className="cursor-pointer text-sm font-medium min-h-11 md:min-h-0">
            {t("settingsMore.swarm.flock.title")}
          </summary>
          <div className="space-y-5 pt-4">
            {gains.map(([key, value]) => (
              <ConfigNumberField
                key={key}
                configKey={`swarm.flock.${key}`}
                id={`swarm-flock-${key}`}
                label={t(`settingsMore.swarm.flock.${key}Label`)}
                hint={t(`settingsMore.swarm.flock.${key}Hint`)}
                value={value}
              />
            ))}
            <ConfigNumberField
              configKey="swarm.flock.radius_m"
              id="swarm-flock-radius"
              label={t("settingsMore.swarm.flock.radiusLabel")}
              hint={t("settingsMore.swarm.flock.radiusHint")}
              value={f.radius_m}
            />
            <ConfigNumberField
              configKey="swarm.flock.neighbors"
              id="swarm-flock-neighbors"
              label={t("settingsMore.swarm.flock.neighborsLabel")}
              hint={t("settingsMore.swarm.flock.neighborsHint")}
              value={f.neighbors}
            />
          </div>
        </details>
      </CardContent>
    </Card>
  );
}

export function SwarmSettings() {
  const { t } = useTranslation();
  const config = useConfig();

  if (config.isLoading) {
    return <p className="text-xs text-muted-foreground">{t("settingsMore.security.readingConfig")}</p>;
  }
  if (config.isError) {
    return (
      <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
        {t("settingsMore.swarm.readError")}
      </div>
    );
  }

  return (
    <SwarmSection />
  );
}
