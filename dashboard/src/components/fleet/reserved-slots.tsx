import { Trans, useTranslation } from "react-i18next";

import type { ReservedSlot } from "@ados/web-shared/api/fleet-links.ts";

/** The slots of removed drones that did not confirm, which no new drone gets. */
export function ReservedSlots({ slots }: { slots: readonly ReservedSlot[] }) {
  const { t } = useTranslation();
  return (
    <section className="space-y-2 rounded-lg border border-warn/40 bg-card px-4 py-3 text-sm">
      <h2 className="font-medium text-warn">{t("fleetLinks.reserved.title")}</h2>
      <ul className="space-y-1">
        {slots.map((s) => (
          <li key={s.slot} title={s.device_id}>
            <span className="font-medium">{t("fleetLinks.reserved.row", { slot: s.slot, name: s.name })}</span>{" "}
            <span className="text-muted-foreground">{s.reason}</span>
          </li>
        ))}
      </ul>
      <p className="text-muted-foreground">
        <Trans i18nKey="fleetLinks.reserved.help" components={{ code: <code className="font-mono" /> }} />
      </p>
    </section>
  );
}
