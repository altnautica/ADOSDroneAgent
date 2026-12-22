// Single-panel routes wired off the sidebar so ground-station operators
// can drill into Receive / Mesh / Sources without leaving the AppShell.
// Each page is a thin wrapper around the corresponding Home panel.

import { useTranslation } from "react-i18next";

import { RadioSettingsCard } from "@/components/settings/radio-settings-card";
import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";
import { GnssPanel } from "@/components/panels/gnss-panel";
import { LoraPanel } from "@/components/panels/lora-panel";
import { MeshPanel } from "@/components/panels/mesh-panel";
import { SourcesPanel } from "@/components/panels/sources-panel";
import { WfbRxPanel } from "@/components/panels/wfb-rx-panel";
import { UplinkHandoverPanel } from "@/components/panels/uplink-handover-panel";
import { VideoReceivePanel } from "@/components/panels/video-receive-panel";

export function ReceiveRoute() {
  const { t } = useTranslation();
  return (
    <PageShell
      title={t("nav.link")}
      help={t("app.pages.receiveBlurb")}
    >
      <WfbRxPanel />
      <VideoReceivePanel />
      <UplinkHandoverPanel />
      <RadioSettingsCard />
    </PageShell>
  );
}

export function MeshRoute() {
  const { t } = useTranslation();
  return (
    <PageShell
      title={t("nav.mesh")}
      help={t("app.pages.meshBlurb")}
    >
      <MeshPanel />
    </PageShell>
  );
}

export function SourcesRoute() {
  const { t } = useTranslation();
  return (
    <PageShell
      title={t("nav.sources")}
      help={t("app.pages.sourcesBlurb")}
    >
      <SourcesPanel />
    </PageShell>
  );
}

export function GnssRoute() {
  const { t } = useTranslation();
  return (
    <PageShell title={t("nav.gnss")} help={t("app.pages.gnssBlurb")} variant="wide">
      <GnssPanel />
    </PageShell>
  );
}

export function LoraRoute() {
  const { t } = useTranslation();
  return (
    <PageShell title={t("nav.lora")} help={t("app.pages.loraBlurb")}>
      <LoraPanel />
    </PageShell>
  );
}
