import { useQuery } from "@tanstack/react-query";
import { MonitorCog } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { KioskCard } from "@/components/settings/kiosk-card";
import { RiskBadge } from "@/components/settings/risk-badge";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import {
  activeDisplayId,
  DISPLAY_OPTIONS_PATH,
  DISPLAY_POLL_MS,
  displayRows,
  type DisplayOptionsResponse,
} from "@ados/web-shared/settings/display.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { HelpTip } from "@ados/web-shared/ui/help-tip.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

/** The kiosk's switches, and the display overlays the board supports. The
 *  overlays are read-only: installing one edits the boot config. */
export function DisplaySettings() {
  const { t } = useTranslation();
  const opts = useQuery<DisplayOptionsResponse>({
    queryKey: ["display-options"],
    queryFn: () => apiFetch<DisplayOptionsResponse>(DISPLAY_OPTIONS_PATH),
    staleTime: DISPLAY_POLL_MS,
  });
  const rows = displayRows(opts.data);

  return (
    <CardGrid>
      <KioskCard />
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <MonitorCog className="h-3.5 w-3.5" />
            {t("settings.display.title")}
            <HelpTip label={t("common.about", { topic: t("settings.display.title") })}>
              <Trans i18nKey="settings.display.description" components={{ code: <code className="text-xs" /> }} />
            </HelpTip>
            <RiskBadge tone="manual" />
          </CardTitle>
        </CardHeader>
        <CardContent>
          {opts.isError ? (
            <ReadErrorCard message={t("io.display.readFailed")} onRetry={() => void opts.refetch()} />
          ) : !opts.data ? (
            <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
          ) : (
            <>
              <StatRow label={t("settings.display.active")} value={activeDisplayId(opts.data) ?? t("settings.display.none")} />
              <div className="pb-1 pt-3 text-xs text-muted-foreground">
                {t("settings.display.supportedOnBoard", { board: opts.data.board_id })}
              </div>
              {rows.length === 0 ? (
                <p className="text-sm text-muted-foreground">{t("settings.display.noOverlays")}</p>
              ) : (
                rows.map((d) => (
                  <StatRow
                    key={d.id}
                    label={<span className="font-mono">{d.id}</span>}
                    hint={[d.label, d.resolution].filter(Boolean).join(" · ") + (d.touchChip ? t("settings.display.touchSuffix", { chip: d.touchChip }) : "")}
                    value={d.active ? t("settings.display.activeBadge") : ""}
                    mono={false}
                  />
                ))
              )}
            </>
          )}
        </CardContent>
      </Card>
    </CardGrid>
  );
}
