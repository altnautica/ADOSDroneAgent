// Capture and sensor pages. `/capture` drives the Capture extension's
// capture session (visor); `/sensors` shows the sensor streams on a visor or
// a drone.

import { useTranslation } from "react-i18next";

import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";
import { CapturePanel } from "@/components/panels/capture-panel";
import { SensorsPanel } from "@/components/panels/sensors-panel";

export function CaptureRoute() {
  const { t } = useTranslation();
  return (
    <PageShell title={t("nav.capture")} help={t("app.pages.captureBlurb")}>
      <CapturePanel />
    </PageShell>
  );
}

export function SensorsRoute() {
  const { t } = useTranslation();
  return (
    <PageShell title={t("nav.sensors")} help={t("app.pages.sensorsBlurb")} variant="wide">
      <SensorsPanel />
    </PageShell>
  );
}
