// Single-panel routes wired off the drone-profile sidebar so the
// operator can drill into the WFB-tx surface without leaving the
// AppShell. Each page is a thin wrapper around a Home panel.

import { useTranslation } from "react-i18next";

import { RadioSettingsCard } from "@/components/settings/radio-settings-card";
import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";
import { TxPowerCard } from "@/components/panels/tx-power-card";
import { WfbTxPanel } from "@/components/panels/wfb-tx-panel";

export function TransmitRoute() {
  const { t } = useTranslation();
  return (
    <PageShell
      title={t("nav.transmit")}
      help={t("app.pages.transmitBlurb")}
    >
      <WfbTxPanel />
      <TxPowerCard />
      <RadioSettingsCard />
    </PageShell>
  );
}
