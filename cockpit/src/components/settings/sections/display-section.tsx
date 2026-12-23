// Display: the kiosk's switches, then the display overlays this board supports
// and the active one (`GET /api/v1/setup/display/options`, residual Python).
// The overlays are read-only: installing one edits the boot config and is an
// installer job.

import { useCallback } from "react";
import { Trans, useTranslation } from "react-i18next";

import { EmptyNote, ErrorNote, Row, StaleBadge } from "@/components/ui/data";
import { ListItem } from "@/components/ui/list-item";
import {
  DISPLAY_OPTIONS_PATH,
  DISPLAY_POLL_MS,
  activeDisplayId,
  displayRows,
  type DisplayOptionsResponse,
} from "@ados/web-shared/settings/display.ts";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import "@ados/web-shared/i18n.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";
import { KioskSettings } from "@/components/settings/kiosk-settings";

import { ResidualMissingNote, SectionGroup } from "./section-kit";

export function DisplaySection() {
  return (
    <div className="flex flex-col gap-[0.6rem]">
      <KioskSettings />
      <DisplayOverlays />
    </div>
  );
}

function DisplayOverlays() {
  const { t } = useTranslation();
  const opts = useResource(
    useCallback(
      (s: AbortSignal) => apiFetch<DisplayOptionsResponse>(DISPLAY_OPTIONS_PATH, { signal: s }),
      [],
    ),
    DISPLAY_POLL_MS,
  );

  if (!opts.ready) return <EmptyNote>{t("settings.display.loading")}</EmptyNote>;
  if (opts.status === 501 && opts.data == null) return <ResidualMissingNote />;
  if (opts.data == null) return <ErrorNote onRetry={opts.refresh}>{t("io.display.readFailed")}</ErrorNote>;

  const rows = displayRows(opts.data);
  const active = activeDisplayId(opts.data);

  return (
    <div className="flex flex-col gap-[0.6rem]">
      <p className="px-[0.75rem] text-[0.85rem] text-muted-foreground">
        <Trans i18nKey="settings.display.description" components={{ code: <code className="font-mono" /> }} />
      </p>

      <SectionGroup title={t("settings.display.title")}>
        <Row
          label={t("settings.display.active")}
          value={
            <span className="flex items-center gap-[0.4rem]">
              {active ?? t("settings.display.none")}
              <StaleBadge stale={opts.stale} />
            </span>
          }
          mono
        />
      </SectionGroup>

      <SectionGroup title={t("settings.display.supportedOnBoard", { board: opts.data.board_id })}>
        {rows.length === 0 ? (
          <EmptyNote>{t("settings.display.noOverlays")}</EmptyNote>
        ) : (
          rows.map((d) => (
            <ListItem
              key={d.id}
              headline={<span className="font-mono">{d.id}</span>}
              supporting={[
                d.label,
                d.resolution ? ` · ${d.resolution}` : "",
                d.touchChip ? t("settings.display.touchSuffix", { chip: d.touchChip }) : "",
              ].join("")}
              selected={d.active}
              trailing={
                d.active ? (
                  <span className="text-[0.85rem] text-ok">
                    {t("settings.display.activeBadge")}
                  </span>
                ) : undefined
              }
            />
          ))
        )}
      </SectionGroup>
    </div>
  );
}
