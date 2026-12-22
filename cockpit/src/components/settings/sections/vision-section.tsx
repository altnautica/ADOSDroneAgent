// Vision: the on-board detection engine switch, its inference backend, the
// confidence thresholds of the crop pass and the whole frame (stored as 0..1
// fractions, edited as percents) and the model cache budget. Plain
// config-leaf writes.

import { useTranslation } from "react-i18next";

import { EmptyNote, Row } from "@/components/ui/data";
import { SelectSettingRow, SwitchSettingRow } from "@/components/ui/setting-row";
import {
  CACHE_STEP_MB,
  CONFIDENCE_SCALE,
  VISION_BACKENDS,
  VISION_KEYS,
  confidenceToPct,
  pctToConfidence,
  toBackend,
  type VisionBackend,
} from "@ados/web-shared/settings/vision.ts";
import type { AgentConfig } from "@ados/web-shared/api/types.ts";

import { LeafNumberRow, SectionGroup } from "./section-kit";
import { useAgentConfig, useLeafWriter } from "./section-hooks";

export function VisionSection() {
  const { t } = useTranslation();
  const { config, ready, get } = useAgentConfig();
  const { save } = useLeafWriter();

  if (!ready) return <EmptyNote>{t("settingsMore.security.readingConfig")}</EmptyNote>;
  if (config == null) return <EmptyNote>{t("settingsMore.vision.readError")}</EmptyNote>;
  const vision = get<AgentConfig["vision"] | null>("vision", null);
  if (!vision) return <EmptyNote>{t("settingsMore.vision.unavailable")}</EmptyNote>;

  const enabled = vision.enabled === true;
  const backend = toBackend(vision.backend);

  return (
    <div className="flex flex-col gap-[0.8rem]">
      <SwitchSettingRow
        title={t("settingsMore.vision.engineLabel")}
        summary={t("settingsMore.vision.engineHint")}
        checked={enabled}
        onChange={(next) => void save(VISION_KEYS.enabled, next)}
      />

      {enabled ? (
        <>
          <SectionGroup title={t("settingsMore.vision.backendTitle")}>
            <p className="px-[0.75rem] text-[0.85rem] leading-relaxed text-muted-foreground">
              {t("settingsMore.vision.backendHint")}
            </p>
            <SelectSettingRow<VisionBackend>
              title={t("settingsMore.vision.backendTitle")}
              summary={t(`settingsMore.vision.backends.${backend}.description` as const)}
              options={VISION_BACKENDS}
              value={backend}
              optionLabel={(o) => t(`settingsMore.vision.backends.${o}.label` as const)}
              onSelect={(o) => {
                if (o !== vision.backend) void save(VISION_KEYS.backend, o);
              }}
            />
          </SectionGroup>

          <SectionGroup>
            <LeafNumberRow
              title={t("settingsMore.vision.confidenceLabel")}
              summary={t("settingsMore.vision.confidenceHint")}
              path={VISION_KEYS.confidence}
              scale={CONFIDENCE_SCALE}
              value={vision.confidence_threshold == null ? null : confidenceToPct(vision.confidence_threshold)}
              format={(pct) => `${pct}%`}
              onCommit={(pct) => save(VISION_KEYS.confidence, pctToConfidence(pct))}
            />
            <LeafNumberRow
              title={t("settingsMore.vision.wholeFrameConfLabel")}
              summary={t("settingsMore.vision.wholeFrameConfHint")}
              path={VISION_KEYS.wholeFrameConf}
              scale={CONFIDENCE_SCALE}
              value={vision.whole_frame_conf == null ? null : confidenceToPct(vision.whole_frame_conf)}
              format={(pct) => `${pct}%`}
              onCommit={(pct) => save(VISION_KEYS.wholeFrameConf, pctToConfidence(pct))}
            />
            <LeafNumberRow
              title={t("settingsMore.vision.cacheLabel")}
              summary={t("settingsMore.vision.cacheHint")}
              path={VISION_KEYS.cacheMb}
              value={vision.models_cache_max_mb}
              step={CACHE_STEP_MB}
              onCommit={(next) => save(VISION_KEYS.cacheMb, next)}
            />
            {vision.models_dir ? <Row label={t("settingsMore.vision.modelsDir")} value={vision.models_dir} /> : null}
          </SectionGroup>
        </>
      ) : null}

      <SectionGroup title={t("settingsMore.vision.managedElsewhere")}>
        <p className="px-[0.75rem] text-[0.85rem] leading-relaxed text-muted-foreground">
          {t("settingsMore.vision.managedElsewhereBody")}
        </p>
      </SectionGroup>
    </div>
  );
}
