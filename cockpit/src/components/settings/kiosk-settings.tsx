// The HDMI kiosk's own switches: on or off, and its output mode. This cockpit
// may be the kiosk, so turning it off is a slide that says the screen goes
// dark; turning it on and the output mode write at once. The running kiosk
// watches its config and applies either itself.

import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";

import { SectionGroup, SlideConfirmDialog } from "@/components/settings/sections/section-kit";
import { EmptyNote, ErrorNote, Row } from "@/components/ui/data";
import { SelectSettingRow, SwitchSettingRow } from "@/components/ui/setting-row";
import { isKiosk } from "@/lib/kiosk";
import { getDisplay, KIOSK_RESOLUTIONS, putDisplay, type DisplayUpdate, type KioskResolution } from "@ados/web-shared/api/ground-io.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import "@ados/web-shared/i18n.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";

const DISPLAY_POLL_MS = 10_000;

export function KioskSettings() {
  const { t } = useTranslation();
  const display = useResource(useCallback((s: AbortSignal) => getDisplay(s), []), DISPLAY_POLL_MS);
  const [busy, setBusy] = useState(false);
  const [offAsked, setOffAsked] = useState(false);
  const d = display.data;

  const write = (update: DisplayUpdate) => {
    setBusy(true);
    putDisplay(update)
      .then(() => toast.ok(t("settings.shared.saved")))
      .catch((err: unknown) => toastFromError(err, t("settings.shared.saveFailed")))
      .finally(() => {
        setBusy(false);
        display.refresh();
      });
  };

  if (!d) {
    return display.ready ? (
      <ErrorNote onRetry={display.refresh}>{t("io.display.readFailed")}</ErrorNote>
    ) : (
      <EmptyNote>{t("common.loading")}</EmptyNote>
    );
  }
  const resolution = KIOSK_RESOLUTIONS.find((r) => r === d.resolution) ?? "auto";
  return (
    <SectionGroup title={t("io.display.title")}>
      <SwitchSettingRow
        title={t("io.display.kiosk")}
        checked={d.kioskEnabled}
        enabled={!busy && !display.stale}
        onChange={(next) => (next ? write({ kiosk_enabled: true }) : setOffAsked(true))}
      />
      <SelectSettingRow<KioskResolution>
        title={t("io.display.resolution")}
        options={KIOSK_RESOLUTIONS}
        value={resolution}
        optionLabel={(r) => (r === "auto" ? t("io.display.auto") : r)}
        enabled={!busy && !display.stale}
        onSelect={(r) => write({ resolution: r })}
      />
      <Row label={t("io.display.target")} value={d.kioskTargetUrl ?? t("io.display.default")} />
      {offAsked ? (
        <SlideConfirmDialog
          title={t("io.display.offTitle")}
          slideLabel={t("io.display.offSlide")}
          onConfirmed={() => {
            setOffAsked(false);
            write({ kiosk_enabled: false });
          }}
          onDismiss={() => setOffAsked(false)}
        >
          {isKiosk() ? t("io.display.offBodyHere") : t("io.display.offBody")}
        </SlideConfirmDialog>
      ) : null}
    </SectionGroup>
  );
}
