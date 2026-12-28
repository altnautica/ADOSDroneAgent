import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import type { RouterView } from "@ados/web-shared/agent-api.generated.ts";
import { DASH } from "@ados/web-shared/format.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

/** The fleet router: this station's address on it, and the drones on each of its
 *  access points. */
export function RouterCard({ router }: { router: RouterView }) {
  const { t } = useTranslation();
  const up = router.problem === null;
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center justify-between gap-2">
          {t("fleetLinks.router.title")}
          <Badge variant={up ? "success" : "error"}>{up ? t("fleetLinks.up") : t("fleetLinks.down")}</Badge>
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        {up ? null : <p className="text-sm text-destructive">{router.problem}</p>}
        <div>
          <StatRow label={t("fleetLinks.router.ssid")} value={router.ssid || DASH} />
          <StatRow label={t("fleetLinks.router.address")} value={router.addr ?? DASH} />
          {router.aps.map((ap) => (
            <StatRow
              key={ap.id}
              label={t("fleetLinks.router.ap", { bssid: ap.bssid })}
              value={
                <>
                  {t("fleetLinks.router.drones", { count: ap.drones })}
                  {ap.down > 0 ? <span className="block text-xs">{t("fleetLinks.router.lowered", { count: ap.down })}</span> : null}
                </>
              }
              tone={ap.down > 0 ? "warn" : undefined}
              mono={false}
            />
          ))}
        </div>
        {router.aps.length === 0 ? <p className="text-sm text-muted-foreground">{t("fleetLinks.router.noDrones")}</p> : null}
      </CardContent>
    </Card>
  );
}
