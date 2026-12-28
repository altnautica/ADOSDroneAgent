import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { frozenSeconds, retryTone, signalTone, videoKbps } from "@/lib/fleet-links";
import type { FleetMember, RadioGroupView } from "@ados/web-shared/api/fleet-links.ts";
import { DASH, fmtBitrate, fmtDbm, fmtMbps, fmtNum, fmtPct, fmtRelativeTime } from "@ados/web-shared/format.ts";
import type { Tone } from "@ados/web-shared/tone.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { HelpTip } from "@ados/web-shared/ui/help-tip.tsx";

/** Heard this recently reads "Now": the station's clock is known to 2 s. */
const NOW_MS = 3_000;

const TONE: Record<Tone, string> = {
  ok: "text-ok",
  warn: "text-warn",
  err: "text-destructive",
  muted: "text-muted-foreground",
};

function Reading({ tone, children }: { tone?: Tone; children: ReactNode }) {
  return (
    <td className={cn("whitespace-nowrap px-3 py-2 text-right font-mono tabular-nums", tone && TONE[tone])}>{children}</td>
  );
}

function DroneRow({ m, groups, nodeMs }: { m: FleetMember; groups: readonly RadioGroupView[]; nodeMs: number }) {
  const { t } = useTranslation();
  const kbps = videoKbps(m);
  const frozen = frozenSeconds(m);
  const group = groups.find((g) => g.id === m.group);

  function link(): string {
    if (m.moving) return t("fleetLinks.link.moving");
    switch (m.bearer) {
      case "wifi":
        if (m.via_router) return t("fleetLinks.link.router");
        return m.ap_id === null ? t("fleetLinks.link.wifi") : t("fleetLinks.link.wifiOn", { id: m.ap_id.toUpperCase() });
      case "rtl":
        return group ? t("fleetLinks.link.radioOn", { channel: group.channel }) : t("fleetLinks.link.radio");
      case "none":
        return t("fleetLinks.link.none");
    }
  }

  const tier = t(`fleetLinks.tier.${m.tier}`);
  return (
    <tr className="border-t border-border/50" data-slot={m.slot}>
      <th scope="row" className="sticky left-0 bg-card px-3 py-2 text-left font-normal">
        <span className="flex items-baseline gap-2">
          <span className="w-5 shrink-0 text-right font-mono text-xs tabular-nums text-muted-foreground">{m.slot}</span>
          <span className="max-w-[14rem] truncate" title={m.device_id}>
            {m.name}
          </span>
        </span>
        {m.system_id_conflict ? (
          <span className="block max-w-[16rem] pl-7 text-xs text-muted-foreground">{t("fleetLinks.idConflict")}</span>
        ) : null}
      </th>
      <td className={cn("whitespace-nowrap px-3 py-2", m.bearer === "none" && "text-destructive")}>{link()}</td>
      <Reading tone={signalTone(m.signal_dbm)}>{fmtDbm(m.signal_dbm)}</Reading>
      <Reading>{fmtMbps(m.rx_mbps)}</Reading>
      <Reading tone={retryTone(m.retry_pct)}>{fmtPct(m.retry_pct)}</Reading>
      <td className="whitespace-nowrap px-3 py-2">
        {m.focus ? t("fleetLinks.tierFocus", { tier }) : m.tier_pinned ? t("fleetLinks.tierFixed", { tier }) : tier}
      </td>
      <Reading tone={frozen !== null || kbps === 0 ? "warn" : undefined}>
        {kbps === 0 ? t("fleetLinks.noVideo") : fmtBitrate(kbps)}
        {frozen !== null ? <span className="block text-xs">{t("fleetLinks.frozen", { seconds: frozen })}</span> : null}
      </Reading>
      <Reading>{m.detections_hz === null ? DASH : t("fleetLinks.hz", { rate: fmtNum(m.detections_hz, 0) })}</Reading>
      <Reading>
        {m.last_seen_ms === null
          ? DASH
          : nodeMs - m.last_seen_ms < NOW_MS
            ? t("fleetLinks.now")
            : fmtRelativeTime(m.last_seen_ms)}
      </Reading>
    </tr>
  );
}

/** Every registered drone in slot order: how it is reached and what it sends. */
export function FleetTable({
  members,
  groups,
  nodeMs,
}: {
  members: readonly FleetMember[];
  groups: readonly RadioGroupView[];
  nodeMs: number;
}) {
  const { t } = useTranslation();
  const word = "px-3 py-2 text-left font-medium";
  const number = "px-3 py-2 text-right font-medium";
  return (
    <div className="overflow-x-auto rounded-lg border border-border bg-card">
      <table className="w-full min-w-[56rem] text-sm">
        <caption className="sr-only">{t("fleetLinks.tableCaption")}</caption>
        <thead className="text-xs text-muted-foreground">
          <tr>
            <th scope="col" className={cn(word, "sticky left-0 bg-card")}>
              {t("fleetLinks.col.drone")}
            </th>
            <th scope="col" className={word}>
              {t("fleetLinks.col.link")}
            </th>
            <th scope="col" className={number}>
              {t("fleetLinks.col.signal")}
            </th>
            <th scope="col" className={number}>
              {t("fleetLinks.col.speed")}
            </th>
            <th scope="col" className={number}>
              <span className="inline-flex items-center gap-1">
                {t("fleetLinks.col.loss")}
                <HelpTip label={t("common.about", { topic: t("fleetLinks.col.loss") })}>{t("fleetLinks.lossHelp")}</HelpTip>
              </span>
            </th>
            <th scope="col" className={word}>
              {t("fleetLinks.col.tier")}
            </th>
            <th scope="col" className={number}>
              {t("fleetLinks.col.video")}
            </th>
            <th scope="col" className={number}>
              {t("fleetLinks.col.boxes")}
            </th>
            <th scope="col" className={number}>
              {t("fleetLinks.col.lastSeen")}
            </th>
          </tr>
        </thead>
        <tbody>
          {members.map((m) => (
            <DroneRow key={m.device_id} m={m} groups={groups} nodeMs={nodeMs} />
          ))}
        </tbody>
      </table>
    </div>
  );
}
