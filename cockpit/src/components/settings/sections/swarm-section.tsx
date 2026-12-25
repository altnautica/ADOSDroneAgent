// Swarm: the node's swarm participation, mode, default formation, spacing and
// the return height each slot gets.
// The onboard swarm runtime reads these live and commands the flight
// controller while enabled, so turning it on asks first. Plain config-leaf
// writes.

import { useTranslation } from "react-i18next";

import { EmptyNote } from "@/components/ui/data";
import { SelectSettingRow, SwitchSettingRow } from "@/components/ui/setting-row";
import {
  FORMATIONS,
  FORMATION_LABEL,
  SWARM_KEYS,
  SWARM_MODES,
  swarmModeLocked,
  toFormation,
  toSwarmMode,
  type SwarmMode,
} from "@ados/web-shared/settings/swarm.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import type { AgentConfig } from "@ados/web-shared/api/types.ts";

import { LeafNumberRow, SectionGroup } from "./section-kit";
import { useAgentConfig, useAskedLeaf } from "./section-hooks";

export function SwarmSection() {
  const { t } = useTranslation();
  const { config, ready, get } = useAgentConfig();
  const { save, dialog } = useAskedLeaf();

  if (!ready) return <EmptyNote>{t("settingsMore.security.readingConfig")}</EmptyNote>;
  if (config == null) return <EmptyNote>{t("settingsMore.swarm.readError")}</EmptyNote>;
  const swarm = get<AgentConfig["swarm"] | null>("swarm", null);
  if (!swarm) return <EmptyNote>{t("settingsMore.swarm.unavailable")}</EmptyNote>;

  const formation = toFormation(swarm.default_formation);
  const mode = toSwarmMode(swarm.mode);
  const returns = swarm.return_heights ?? {};
  const isLocked = (m: SwarmMode) => swarmModeLocked(m, swarm.experimental_motion);
  const modeSummary = mode ? t(`settingsMore.swarm.mode.${mode}Desc`) : t("settingsMore.swarm.mode.hint");

  return (
    <div className="flex flex-col gap-[0.8rem]">
      <div className="rounded-md bg-input/40 px-[0.75rem] py-[0.5rem] text-[0.85rem] leading-relaxed text-muted-foreground">
        {t("settingsMore.swarm.configOnlyBanner")}
      </div>

      <SwitchSettingRow
        title={t("settingsMore.swarm.participationLabel")}
        summary={t("settingsMore.swarm.participationHint")}
        configKey={SWARM_KEYS.enabled}
        checked={swarm.enabled}
        onChange={(next) => void save(SWARM_KEYS.enabled, next)}
      />
      {dialog}

      <SectionGroup>
        <SelectSettingRow<string>
          title={t("settingsMore.swarm.mode.title")}
          summary={SWARM_MODES.some(isLocked) ? `${mode && isLocked(mode) ? "" : `${modeSummary} `}${specText("refusal.swarm_motion_locked")}` : modeSummary}
          options={SWARM_MODES}
          value={mode ?? ""}
          optionLabel={(o) => {
            const m = toSwarmMode(o);
            return m ? t(`settingsMore.swarm.mode.${m}`) : t("settings.shared.unknown");
          }}
          optionEnabled={(o) => {
            const m = toSwarmMode(o);
            return m !== null && !isLocked(m);
          }}
          onSelect={(o) => {
            if (o !== mode) void save(SWARM_KEYS.mode, o);
          }}
        />
        <SelectSettingRow<string>
          title={t("settingsMore.swarm.formationTitle")}
          summary={formation ? t(FORMATION_LABEL[formation].descriptionKey) : t("settingsMore.swarm.formationHint")}
          options={FORMATIONS}
          value={formation ?? ""}
          optionLabel={(o) => {
            const f = toFormation(o);
            return f ? t(FORMATION_LABEL[f].labelKey) : t("settings.shared.unknown");
          }}
          onSelect={(o) => {
            if (o !== formation) void save(SWARM_KEYS.formation, o);
          }}
        />
        <LeafNumberRow
          title={t("settingsMore.swarm.spacingLabel")}
          summary={t("settingsMore.swarm.spacingHint")}
          path={SWARM_KEYS.spacing}
          value={swarm.default_spacing}
          onCommit={(next) => save(SWARM_KEYS.spacing, next)}
        />
      </SectionGroup>

      <SectionGroup>
        <LeafNumberRow
          title={t("settingsMore.swarm.returnHeights.baseLabel")}
          summary={t("settingsMore.swarm.returnHeights.hint")}
          path={SWARM_KEYS.returnBase}
          value={returns.base_m}
          max={returns.max_m}
          onCommit={(next) => save(SWARM_KEYS.returnBase, next)}
        />
        <LeafNumberRow
          title={t("settingsMore.swarm.returnHeights.stepLabel")}
          path={SWARM_KEYS.returnStep}
          value={returns.step_m}
          onCommit={(next) => save(SWARM_KEYS.returnStep, next)}
        />
        <LeafNumberRow
          title={t("settingsMore.swarm.returnHeights.maxLabel")}
          path={SWARM_KEYS.returnMax}
          value={returns.max_m}
          min={returns.base_m}
          onCommit={(next) => save(SWARM_KEYS.returnMax, next)}
        />
      </SectionGroup>
    </div>
  );
}
