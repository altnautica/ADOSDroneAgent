// The fleet router on the Hotspot page, to read only: its name, this station's
// address on it, and what keeps drones from using it.

import { Trans, useTranslation } from "react-i18next";

import { Row, StaleBadge } from "@/components/ui/data";
import type { FleetRouterView } from "@ados/web-shared/agent-api.generated.ts";
import { DASH } from "@ados/web-shared/format.ts";
import "@ados/web-shared/i18n.ts";
import { SectionGroup } from "./section-kit";

/** Nothing while the router is off or not read. */
export function FleetRouterStatus({ router, stale }: { router: FleetRouterView | null; stale: boolean }) {
  const { t } = useTranslation();
  if (!router?.enabled) return null;
  return (
    <SectionGroup
      title={
        <>
          {t("settings.fleetRouter.title")} <StaleBadge stale={stale} />
        </>
      }
    >
      <Row label={t("settings.fleetRouter.ssid")} value={router.ssid || DASH} />
      <Row label={t("settings.fleetRouter.address")} value={router.addr ?? DASH} />
      {router.problem !== null ? (
        <p role="alert" className="px-[0.75rem] text-[0.85rem] text-err">
          {router.problem}
        </p>
      ) : null}
      {router.warnings.map((warning) => (
        <p key={warning} className="px-[0.75rem] text-[0.85rem] text-warn">
          {warning}
        </p>
      ))}
      <p className="px-[0.75rem] text-[0.85rem] text-muted-foreground">
        <Trans i18nKey="cockpit.settingsSections.hotspot.routerElsewhere" components={{ code: <span className="font-mono" /> }} />
      </p>
    </SectionGroup>
  );
}
