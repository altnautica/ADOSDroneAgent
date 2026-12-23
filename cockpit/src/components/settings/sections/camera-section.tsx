// Camera: what the encoder opens and sends (the camera, the picture size and
// the codec), and the image orientation it applies before compression
// (clockwise rotation, horizontal and vertical flip). Plain config-leaf writes.

import { useState } from "react";
import { useTranslation } from "react-i18next";

import { CameraSourcePicker } from "@/components/settings/camera-source-picker";
import { RestartMark } from "@/components/settings/restart-mark";
import { ActionButton, EmptyNote, Row } from "@/components/ui/data";
import { SelectSettingRow, SwitchSettingRow } from "@/components/ui/setting-row";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { DASH } from "@ados/web-shared/format.ts";
import { CAMERA_SOURCE_PATH } from "@ados/web-shared/settings/camera-source.ts";
import {
  CAMERA_KEYS,
  ENCODER_CODEC,
  codecLabel,
  frameSize,
  frameSizeOptions,
  parseFrameSize,
  ROTATIONS,
  ROTATION_HINT,
  rotationLabel,
  toRotation,
  type CameraBlock,
} from "@ados/web-shared/settings/camera.ts";

import { ApplyBar, SectionGroup } from "./section-kit";
import { useAgentConfig, useLeafWriter } from "./section-hooks";

export function CameraSection() {
  const { t } = useTranslation();
  const { config, ready, get } = useAgentConfig();
  const { save, busy } = useLeafWriter();
  // The picked or typed camera; null shows the stored one.
  const [sourceDraft, setSourceDraft] = useState<string | null>(null);

  const camera = config == null ? null : get<CameraBlock | null>("video.camera", null);
  const source = camera?.source ?? "";
  const sourceDirty = sourceDraft !== null && sourceDraft.trim() !== source;
  useDirtyGuard(sourceDirty, "settings-camera-source");

  if (!ready) return <EmptyNote>{t("settings.shared.readingConfig")}</EmptyNote>;
  if (config == null) return <EmptyNote>{t("settings.camera.readFailed")}</EmptyNote>;
  if (!camera) return <EmptyNote>{t("settings.camera.notExposed")}</EmptyNote>;

  const rotation = toRotation(camera.rotation);
  const size = frameSize(camera);
  const unsupported = camera.codec != null && camera.codec !== ENCODER_CODEC;

  const saveSize = async (next: string) => {
    const s = parseFrameSize(next);
    if (!s || next === size) return;
    if (await save(CAMERA_KEYS.width, s.width, { quiet: true })) await save(CAMERA_KEYS.height, s.height);
  };

  return (
    <div className="flex flex-col gap-[0.8rem]">
      <SectionGroup title={t("settings.camera.source")}>
        <p className="px-[0.75rem] text-[0.85rem] leading-relaxed text-muted-foreground">{t("settings.camera.sourceHint")}</p>
        <div className="px-[0.75rem]">
          <RestartMark configKey={CAMERA_SOURCE_PATH} />
        </div>
        <CameraSourcePicker value={sourceDraft ?? source} onChange={setSourceDraft} />
        <ApplyBar
          dirty={sourceDirty}
          canApply={sourceDraft !== null && sourceDraft.trim() !== ""}
          busy={busy}
          onApply={() => {
            if (sourceDraft === null) return;
            void save(CAMERA_SOURCE_PATH, sourceDraft.trim()).then((ok) => {
              if (ok) setSourceDraft(null);
            });
          }}
          onRevert={() => setSourceDraft(null)}
        />
      </SectionGroup>
      <SectionGroup>
        <SelectSettingRow<string>
          title={t("settings.camera.size")}
          summary={t("settings.camera.sizeHint")}
          options={frameSizeOptions(camera)}
          value={size ?? ""}
          optionLabel={(o) => (o === "" ? t("settings.shared.unknown") : o.replace("x", " × "))}
          enabled={!busy}
          onSelect={(o) => void saveSize(o)}
          configKey={CAMERA_KEYS.width}
        />
        <Row
          label={t("settings.camera.codec")}
          hint={
            camera.codec != null && unsupported
              ? t("settings.camera.codecUnsupported", { codec: codecLabel(camera.codec) })
              : t("settings.camera.codecHint")
          }
          value={camera.codec ? codecLabel(camera.codec) : DASH}
          tone={unsupported ? "err" : undefined}
        />
        {unsupported ? (
          <ActionButton label={t("settings.camera.codecReset")} busy={busy} onClick={() => void save(CAMERA_KEYS.codec, ENCODER_CODEC)} />
        ) : null}
      </SectionGroup>
      <SectionGroup>
        <SelectSettingRow<string>
          title={t("settings.camera.rotationTitle")}
          summary={rotation ? t(ROTATION_HINT[rotation]) : undefined}
          options={ROTATIONS}
          value={rotation ?? ""}
          optionLabel={(o) => (o === "" ? t("settings.shared.unknown") : rotationLabel(o))}
          onSelect={(o) => {
            if (o !== rotation) void save(CAMERA_KEYS.rotation, Number(o));
          }}
          configKey={CAMERA_KEYS.rotation}
        />
        <SwitchSettingRow
          title={t("settings.camera.hflip")}
          summary={t("settings.camera.hflipHint")}
          configKey={CAMERA_KEYS.hflip}
          checked={camera.hflip}
          onChange={(next) => void save(CAMERA_KEYS.hflip, next)}
        />
        <SwitchSettingRow
          title={t("settings.camera.vflip")}
          summary={t("settings.camera.vflipHint")}
          configKey={CAMERA_KEYS.vflip}
          checked={camera.vflip}
          onChange={(next) => void save(CAMERA_KEYS.vflip, next)}
        />
      </SectionGroup>
    </div>
  );
}
