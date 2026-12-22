import { useTranslation } from "react-i18next";

import {
  ConfigEnumField,
  ConfigNumberField,
  ConfigToggle,
} from "@/components/settings/config-fields";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { SettingHead } from "@/components/settings/setting-head";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";
import { useConfig } from "@/hooks/use-config";
import { visionBackendOptions } from "@/lib/vision-backends";
import { detectionDemandOptions } from "@/lib/vision-demand";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

/** The detector's per-camera rate when `detector.rate_hz` is absent. */
const DEFAULT_DETECTOR_RATE_HZ = 10;

/** The detector's inference threads when `detector.threads` is absent. */
const DEFAULT_DETECTOR_THREADS = 2;

/** The depth model's threads when `depth.threads` is absent. */
const DEFAULT_DEPTH_THREADS = 2;

/** The depth pace when `depth.rate_hz` is absent: on the Rockchip
 *  accelerator, and on the CPU runtime. */
const DEPTH_RATE_ACCEL_HZ = 5;
const DEPTH_RATE_CPU_HZ = 2;

export function VisionSettings() {
  const { t } = useTranslation();
  const config = useConfig();

  if (config.isLoading) {
    return <p className="text-xs text-muted-foreground">{t("settingsMore.security.readingConfig")}</p>;
  }
  if (config.isError) {
    return (
      <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
        {t("settingsMore.vision.readError")}
      </div>
    );
  }

  const vision = config.data?.vision;
  if (!vision) {
    return (
      <Card>
        <CardContent className="pt-4 text-sm text-muted-foreground">
          {t("settingsMore.vision.unavailable")}
        </CardContent>
      </Card>
    );
  }

  const enabled = vision.enabled === true;

  return (
    <CardGrid>
      <Card>
        <CardContent className="pt-4 space-y-5">
          <ConfigToggle
            configKey="vision.enabled"
            label={t("settingsMore.vision.engineLabel")}
            hint={t("settingsMore.vision.engineHint")}
            value={vision.enabled}
          />
        </CardContent>
      </Card>

      {enabled && (
        <>
          <Card>
            <CardContent className="pt-4 space-y-4">
              <SettingHead title={t("settingsMore.vision.backendTitle")} help={t("settingsMore.vision.backendHint")} />
              <ConfigEnumField
                configKey="vision.backend"
                value={vision.backend}
                options={visionBackendOptions(t)}
                columns={2}
              />
            </CardContent>
          </Card>

          <Card>
            <CardContent className="pt-4 space-y-5">
              <ConfigNumberField
                configKey="vision.confidence_threshold"
                id="vision-confidence"
                label={t("settingsMore.vision.confidenceLabel")}
                hint={t("settingsMore.vision.confidenceHint")}
                value={vision.confidence_threshold}
              />
              <ConfigNumberField
                configKey="vision.whole_frame_conf"
                id="vision-whole-frame-conf"
                label={t("settingsMore.vision.wholeFrameConfLabel")}
                hint={t("settingsMore.vision.wholeFrameConfHint")}
                value={vision.whole_frame_conf}
              />
              <div className="border-t border-border pt-5">
                <ConfigNumberField
                  configKey="vision.models_cache_max_mb"
                  id="vision-cache"
                  label={t("settingsMore.vision.cacheLabel")}
                  hint={t("settingsMore.vision.cacheHint")}
                  value={vision.models_cache_max_mb}
                />
              </div>
              {vision.models_dir && (
                <div className="border-t border-border pt-5">
                  <StatRow label={t("settingsMore.vision.modelsDir")} value={vision.models_dir} />
                </div>
              )}
            </CardContent>
          </Card>

          <Card>
            <CardContent className="pt-4 space-y-5">
              <div className="space-y-4">
                <SettingHead title={t("settingsMore.vision.demandTitle")} help={t("settingsMore.vision.demandHint")} />
                <ConfigEnumField
                  configKey="vision.detection_demand"
                  value={vision.detection_demand}
                  options={detectionDemandOptions(t)}
                  columns={2}
                />
              </div>
              <div className="border-t border-border pt-5">
                <ConfigNumberField
                  configKey="vision.designate_hold_s"
                  id="vision-designate-hold"
                  label={t("settingsMore.vision.designateHoldLabel")}
                  hint={t("settingsMore.vision.designateHoldHint")}
                  value={vision.designate_hold_s}
                />
              </div>
              <div className="border-t border-border pt-5">
                <ConfigNumberField
                  configKey="vision.max_box_area_frac"
                  id="vision-max-box-area"
                  label={t("settingsMore.vision.maxBoxAreaLabel")}
                  hint={t("settingsMore.vision.maxBoxAreaHint")}
                  value={vision.max_box_area_frac}
                />
              </div>
              <div className="border-t border-border pt-5">
                <ConfigNumberField
                  configKey="vision.decode_threads"
                  id="vision-decode-threads"
                  label={t("settingsMore.vision.decodeThreadsLabel")}
                  hint={t("settingsMore.vision.decodeThreadsHint")}
                  value={vision.decode_threads}
                />
              </div>
            </CardContent>
          </Card>

          <Card>
            <CardContent className="pt-4 space-y-5">
              <SettingHead title={t("settingsMore.vision.detectorTitle")} />
              {vision.detector ? (
                <>
                  <ConfigNumberField
                    configKey="vision.detector.rate_hz"
                    id="vision-detector-rate"
                    label={t("settingsMore.vision.detectorRateLabel")}
                    hint={t("settingsMore.vision.detectorRateHint")}
                    value={vision.detector.rate_hz ?? DEFAULT_DETECTOR_RATE_HZ}
                  />
                  <div className="border-t border-border pt-5">
                    <ConfigNumberField
                      configKey="vision.detector.threads"
                      id="vision-detector-threads"
                      label={t("settingsMore.vision.detectorThreadsLabel")}
                      hint={t("settingsMore.vision.detectorThreadsHint")}
                      value={vision.detector.threads ?? DEFAULT_DETECTOR_THREADS}
                    />
                  </div>
                </>
              ) : (
                <p className="text-xs text-muted-foreground leading-relaxed">
                  {t("settingsMore.vision.noDetector")}
                </p>
              )}
            </CardContent>
          </Card>

          <Card>
            <CardContent className="pt-4 space-y-5">
              <ConfigToggle
                configKey="vision.depth.enabled"
                label={t("settingsMore.vision.depthLabel")}
                hint={t("settingsMore.vision.depthHint")}
                value={vision.depth?.enabled ?? true}
              />
              {(vision.depth?.enabled ?? true) && (
                <>
                  <div className="border-t border-border pt-5">
                    <ConfigNumberField
                      configKey="vision.depth.rate_hz"
                      id="vision-depth-rate"
                      label={t("settingsMore.vision.depthRateLabel")}
                      hint={t("settingsMore.vision.depthRateHint")}
                      value={
                        vision.depth?.rate_hz ??
                        (vision.backend === "rknn" ? DEPTH_RATE_ACCEL_HZ : DEPTH_RATE_CPU_HZ)
                      }
                    />
                  </div>
                  <div className="border-t border-border pt-5">
                    <ConfigNumberField
                      configKey="vision.depth.threads"
                      id="vision-depth-threads"
                      label={t("settingsMore.vision.depthThreadsLabel")}
                      hint={t("settingsMore.vision.depthThreadsHint")}
                      value={vision.depth?.threads ?? DEFAULT_DEPTH_THREADS}
                    />
                  </div>
                </>
              )}
            </CardContent>
          </Card>
        </>
      )}

      {/* Honest boundary: model selection is managed elsewhere. */}
      <p className="card-grid-full text-xs text-muted-foreground">{t("settingsMore.vision.managedElsewhereBody")}</p>
    </CardGrid>
  );
}
