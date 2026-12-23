// What the encoder opens and sends: the camera, the picture size and the
// codec. Any of them applies when the video pipeline next starts.

import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfigSelectField, ConfigTextField } from "@/components/settings/config-fields";
import { SettingHead } from "@/components/settings/setting-head";
import { Button } from "@/components/ui/button";
import { useConfig } from "@/hooks/use-config";
import { noteSaved } from "@/stores/restart-store";
import { putConfigChecked } from "@ados/web-shared/api/apply-actions.ts";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { DASH } from "@ados/web-shared/format.ts";
import {
  CAMERA_SOURCE_PATH,
  cameraSourceOptions,
  isOtherSource,
  OTHER_SOURCE,
} from "@ados/web-shared/settings/camera-source.ts";
import {
  CAMERA_KEYS,
  codecLabel,
  ENCODER_CODEC,
  frameSize,
  frameSizeOptions,
  parseFrameSize,
  type CameraBlock,
} from "@ados/web-shared/settings/camera.ts";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

interface CamerasWire {
  cameras?: Array<{ device_path?: string; label?: string }>;
}

export function CameraStreamCard({ camera }: { camera: CameraBlock }) {
  const { t } = useTranslation();
  const config = useConfig();
  const cameras = useQuery({
    queryKey: ["video-cameras", "/api/video/cameras"],
    queryFn: ({ signal }) => apiFetch<CamerasWire>("/api/video/cameras", { signal }),
    refetchInterval: 15_000,
  });
  const [typing, setTyping] = useState(false);
  const [busy, setBusy] = useState(false);

  const source = camera.source ?? "";
  const options = cameraSourceOptions(
    (cameras.data?.cameras ?? []).map((c) => ({ devicePath: c.device_path ?? "", label: c.label ?? "" })),
  );
  const other = typing || isOtherSource(source, options);
  const codec = camera.codec;
  const unsupported = codec != null && codec !== ENCODER_CODEC;

  async function resetCodec() {
    setBusy(true);
    try {
      await putConfigChecked(CAMERA_KEYS.codec, ENCODER_CODEC);
      toast.ok(t("settings.shared.saved"));
      noteSaved(CAMERA_KEYS.codec);
      void config.refetch();
    } catch (err) {
      toastFromError(err, t("settings.shared.saveFailed"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card>
      <CardContent className="space-y-4 pt-4">
        <SettingHead title={t("settings.camera.streamTitle")} />
        <ConfigSelectField
          configKey={CAMERA_SOURCE_PATH}
          id="camera-source"
          label={t("settings.camera.source")}
          hint={t("settings.camera.sourceHint")}
          value={other ? OTHER_SOURCE : source}
          options={[...options, { value: OTHER_SOURCE, label: t("cockpit.settingsSections.camera.sourceOther") }]}
          write={async (next) => {
            setTyping(next === OTHER_SOURCE);
            if (next === OTHER_SOURCE) return false;
            await putConfigChecked(CAMERA_SOURCE_PATH, next);
            return true;
          }}
        />
        {cameras.isError ? (
          <p className="text-xs text-destructive">{t("cockpit.settingsSections.camera.sourceReadFailed")}</p>
        ) : null}
        {other ? (
          <ConfigTextField
            configKey={CAMERA_SOURCE_PATH}
            id="camera-source-path"
            label={t("cockpit.settingsSections.camera.sourceOther")}
            value={source}
            required
          />
        ) : null}
        <ConfigSelectField
          configKey={CAMERA_KEYS.width}
          id="camera-size"
          label={t("settings.camera.size")}
          hint={t("settings.camera.sizeHint")}
          value={frameSize(camera) ?? undefined}
          options={frameSizeOptions(camera).map((v) => ({ value: v, label: v.replace("x", " × ") }))}
          write={async (next) => {
            const size = parseFrameSize(next);
            if (!size) return false;
            await putConfigChecked(CAMERA_KEYS.width, size.width);
            await putConfigChecked(CAMERA_KEYS.height, size.height);
            return true;
          }}
        />
        <StatRow
          label={t("settings.camera.codec")}
          hint={t("settings.camera.codecHint")}
          value={codec == null ? DASH : codecLabel(codec)}
          tone={unsupported ? "err" : undefined}
        />
        {unsupported ? (
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="min-w-0 flex-1 text-xs text-destructive">{t("settings.camera.codecUnsupported", { codec: codecLabel(codec) })}</p>
            <Button size="sm" variant="outline" disabled={busy} onClick={() => void resetCodec()}>
              {t("settings.camera.codecReset")}
            </Button>
          </div>
        ) : null}
      </CardContent>
    </Card>
  );
}
