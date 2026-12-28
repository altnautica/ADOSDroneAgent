import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import type { HotspotView, RadioGroupView } from "@ados/web-shared/api/fleet-links.ts";
import { DASH, fmtPct } from "@ados/web-shared/format.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { Meter } from "@ados/web-shared/ui/meter.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

/** The busy share past which the station lowers video on a channel. */
const BUSY_WARN_PCT = 70;

/** One hotspot radio: its channel, how full it is and why it is down. */
export function HotspotCard({ h }: { h: HotspotView }) {
  const { t } = useTranslation();
  const name = t("fleetLinks.hotspot.title", { id: h.id.toUpperCase() });
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center justify-between gap-2">
          {name}
          <Badge variant={h.up ? "success" : "error"}>{h.up ? t("fleetLinks.up") : t("fleetLinks.down")}</Badge>
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        {h.error !== null || !h.up ? (
          <p className="text-sm text-destructive">{h.error ?? t("fleetLinks.noReason")}</p>
        ) : null}
        <StatRow
          label={t("fleetLinks.channel")}
          value={t("fleetLinks.channelWidth", { channel: h.channel, width: h.width_mhz })}
        />
        <Meter
          value={h.stations}
          max={h.max_stations}
          warnAt={100}
          errAt={101}
          label={t("fleetLinks.hotspot.stations")}
          display={`${h.stations ?? DASH}/${h.max_stations}`}
          ariaLabel={t("fleetLinks.hotspot.stationsOf", { name })}
        />
        <Meter
          value={h.busy_pct}
          warnAt={BUSY_WARN_PCT}
          label={t("fleetLinks.busy")}
          display={fmtPct(h.busy_pct)}
          ariaLabel={t("fleetLinks.busyOf", { name })}
        />
      </CardContent>
    </Card>
  );
}

/** One long-range radio channel and the adapters that serve it. */
export function RadioGroupCard({ g }: { g: RadioGroupView }) {
  const { t } = useTranslation();
  const name = t("fleetLinks.radio.title", { channel: g.channel });
  const up = g.adapters.some((a) => a.up);
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center justify-between gap-2">
          {name}
          <Badge variant={up ? "success" : "error"}>{up ? t("fleetLinks.up") : t("fleetLinks.down")}</Badge>
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        <div>
          <StatRow label={t("fleetLinks.radio.drones")} value={g.drones} />
          <StatRow label={t("fleetLinks.col.loss")} value={fmtPct(g.loss_pct)} />
          {g.adapters.map((a) => (
            <StatRow
              key={a.id}
              label={t("fleetLinks.radio.adapter", { id: a.id })}
              value={
                !a.up
                  ? t("fleetLinks.radio.adapterDown")
                  : a.role === "rxtx"
                    ? t("fleetLinks.radio.sendsReceives")
                    : t("fleetLinks.radio.receives")
              }
              tone={a.up ? undefined : "err"}
              mono={false}
            />
          ))}
        </div>
        <Meter
          value={g.busy_pct}
          warnAt={BUSY_WARN_PCT}
          label={t("fleetLinks.busy")}
          display={fmtPct(g.busy_pct)}
          ariaLabel={t("fleetLinks.busyOf", { name })}
        />
      </CardContent>
    </Card>
  );
}
