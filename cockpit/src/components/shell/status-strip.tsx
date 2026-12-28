// L3 — the persistent top status strip, present on every screen so the most
// operationally-important state is never more than a glance away (this is the
// primary surface for a DISPLAY-ONLY ground operator with no keyboard/touch). It
// is laid out in three prioritised zones:
//
//   LEFT  — on a ground station, the drone its controls are on (opens the
//           drone picker); then the RF LINK: the one-glance link verdict + RSSI (with bars) + loss + SNR
//           + channel + bitrate. The leading dot and verdict are driven by the
//           agent's link_diag, so a link that is "connected" but actually deaf
//           reads red, not green.
//   RIGHT — BOX / REACH: role, uplink + reachability, pair state, CPU, a
//           threshold-coloured temperature, a wall clock, a recording dot, and a
//           stale badge when the poll is failing.
//
// Every null reading renders an em-dash, never a fabricated zero; a verdict the
// agent has not classified simply omits its chip. Lower-priority items reveal on
// wider panels (md:/lg:) so the essentials always fit an 800px kiosk without a
// scrollbar the operator cannot reach.

import { EthernetPort, MoreHorizontal, Network, Signal, Usb, Wifi, WifiOff, type LucideIcon } from "lucide-react";
import { useCallback, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { DronePickerButton } from "@/components/shell/drone-picker";
import { SignalBars } from "@/components/shell/signal-bars";
import { WallClock } from "@/components/shell/wall-clock";
import { Dot } from "@/components/ui/data";
import { toneClass } from "@/lib/tone";
import type { Tone } from "@ados/web-shared/tone.ts";
import { CHROME } from "@/lib/cockpit-layout";
import { useNavStore } from "@/stores/nav-store";
import { usePilotTargetStore } from "@/stores/pilot-target-store";
import { useStatusStore } from "@/stores/status-store";
import { fmtChannel, fmtDbm, fmtMbps, fmtPct, fmtTemp, DASH } from "@ados/web-shared/format.ts";
import { fmtDb, fmtKbpsAsMbps, fmtLossPct } from "@/lib/format-status";
import { uplinkView } from "@ados/web-shared/api/uplink-handover.ts";
import { linkDiagView, type LinkDiagView } from "@/lib/link-diag";
import type { GsStatus } from "@/lib/types";
import { cn } from "@ados/web-shared/ui/cn.ts";
import "@ados/web-shared/i18n.ts";
import { linkMeasured, stripAwaitingDrone, stripPaired } from "./strip-view";
import { usePanelDismiss } from "./use-panel-dismiss";

/** Map a bare link state string to a tone, the fallback when the agent has not
 *  yet classified the link with a verdict. Only the states that name a fault
 *  are coloured; an unknown or absent state is neutral, never red. */
function stateTone(state: string | null | undefined): Tone {
  switch (state) {
    case "connected":
      return "ok";
    case "degraded":
    case "rf_unverified":
      return "warn";
    case "failed":
    case "error":
      return "err";
    default:
      return "muted";
  }
}

function Item({
  label,
  children,
  className,
}: {
  label: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div className={cn("flex items-baseline gap-[0.3rem] whitespace-nowrap", className)}>
      <span className="text-[0.85rem] text-muted-foreground">
        {label}
      </span>
      <span className="text-[0.85rem] text-surface-foreground">{children}</span>
    </div>
  );
}

/** The one-glance RF verdict pill (icon + short label), tinted by tone. */
export function VerdictChip({ view }: { view: LinkDiagView }) {
  const Icon = view.icon;
  const tint =
    view.tone === "ok"
      ? "bg-ok/15"
      : view.tone === "warn"
        ? "bg-warn/15"
        : view.tone === "err"
          ? "bg-err/15"
          : "bg-muted-foreground/15";
  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center gap-[0.28rem] whitespace-nowrap rounded-full px-[0.42rem] py-[0.08rem]",
        tint,
      )}
    >
      <Icon className={cn("h-[0.85rem] w-[0.85rem]", toneClass(view.tone))} aria-hidden />
      <span className={cn("text-[0.85rem] font-medium", toneClass(view.tone))}>{view.label}</span>
    </span>
  );
}

/** LEFT zone — the RF link: verdict, RSSI and loss only. */
function LinkZone({ link }: { link: GsStatus["link"] | undefined }) {
  const { t } = useTranslation();
  const view = linkDiagView(link?.link_diag);
  const dotTone = view ? view.tone : stateTone(link?.state);
  // Nothing decoded: loss is not measured, so show a dash, never 0.0%.
  const loss = linkMeasured(link) ? (link?.loss_percent ?? null) : null;

  return (
    <div className="flex shrink-0 items-center gap-[0.6rem] whitespace-nowrap">
      <Dot tone={dotTone} />
      {view ? <VerdictChip view={view} /> : null}
      <span className="inline-flex items-center gap-[0.32rem]">
        <SignalBars rssi={link?.rssi_dbm} tone={dotTone} />
        <span className="font-mono text-[0.85rem] text-surface-foreground">{fmtDbm(link?.rssi_dbm)}</span>
      </span>
      <Item label={t("cockpit.shell.strip.loss")}>
        <span className={loss != null && loss > 5 ? "text-warn" : undefined}>{fmtLossPct(loss)}</span>
      </Item>
    </div>
  );
}

/** The uplink's icon by its kind (`network.uplink_type`): Wi-Fi only for a
 *  Wi-Fi uplink; an interface the agent names but does not classify reads
 *  as a generic network. */
const UPLINK_ICON: Readonly<Record<string, LucideIcon>> = { eth: EthernetPort, wifi: Wifi, cellular: Signal, usb: Usb };

/** The secondary readings (SNR, channel, rate, role, uplink, CPU), shown in a
 *  panel under the strip on tap so the strip never overflows. It closes on
 *  Escape, on a press outside it, and when the screen changes. */
function MoreZone({ status }: { status: GsStatus | null }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLDivElement>(null);
  const close = useCallback(() => setOpen(false), []);
  usePanelDismiss(open, anchor, close);
  const screen = useNavStore((s) => `${s.activeTabId}/${s.detailStack.join("/")}`);
  const [openedOn, setOpenedOn] = useState(screen);
  if (openedOn !== screen) {
    setOpenedOn(screen);
    setOpen(false);
  }
  const link = status?.link;
  const measured = linkMeasured(link);
  const bitrate = !measured
    ? DASH
    : link?.bitrate_mbps != null
      ? fmtMbps(link.bitrate_mbps)
      : fmtKbpsAsMbps(link?.bitrate_kbps);
  const role = status?.role?.current;
  const uplink = status?.network?.uplink_type;
  const uplinkReachable = status?.network?.uplink_reachable;
  const UplinkIcon = (uplink && UPLINK_ICON[uplink]) || Network;

  return (
    <div ref={anchor} className="relative shrink-0">
      <button
        type="button"
        className="inline-flex min-h-[48px] min-w-[48px] items-center justify-center rounded px-[0.4rem] text-muted-foreground hover:text-surface-foreground"
        aria-expanded={open}
        aria-label={t("cockpit.shell.strip.more")}
        onClick={() => setOpen((v) => !v)}
      >
        <MoreHorizontal className="h-[1rem] w-[1rem]" aria-hidden />
      </button>
      {open ? (
        <div className="absolute right-0 top-full z-50 mt-[0.3rem] flex flex-col gap-[0.35rem] rounded-md border border-border bg-surface px-[0.75rem] py-[0.5rem] shadow-lg">
          <Item label={t("cockpit.shell.strip.snr")}>{measured ? fmtDb(link?.snr_db) : DASH}</Item>
          <Item label={t("cockpit.shell.strip.channel")}>{fmtChannel(link?.channel)}</Item>
          <Item label={t("cockpit.shell.strip.rate")}>{bitrate}</Item>
          {role ? <Item label={t("cockpit.shell.strip.role")}>{role}</Item> : null}
          <Item label={t("cockpit.shell.strip.uplink")}>
            <span className="inline-flex items-center gap-[0.25rem]">
              {/* Reachability is three-state: absent is UNKNOWN, not offline. */}
              {uplinkReachable === true ? (
                <UplinkIcon className="h-[0.85rem] w-[0.85rem] text-ok" aria-hidden />
              ) : uplinkReachable === false ? (
                uplink === "wifi" ? (
                  <WifiOff className="h-[0.85rem] w-[0.85rem] text-muted-foreground" aria-hidden />
                ) : (
                  <UplinkIcon className="h-[0.85rem] w-[0.85rem] text-muted-foreground" aria-hidden />
                )
              ) : null}
              {uplink ?? DASH}
            </span>
          </Item>
          <Item label={t("cockpit.shell.strip.cpu")}>{fmtPct(status?.system?.cpu_pct ?? null)}</Item>
        </div>
      ) : null}
    </div>
  );
}

/** RIGHT zone — the box state: pair, temperature, clock. */
function BoxZone({ status, stale }: { status: GsStatus | null; stale: boolean }) {
  const { t } = useTranslation();
  const paired = stripPaired(status);
  const temp = status?.system?.temp_c ?? null;
  const recording = status?.recording === true || status?.video?.recording === true;
  const tempClass = temp == null ? undefined : temp >= 80 ? "text-err" : temp >= 70 ? "text-warn" : undefined;
  const uplinkState = uplinkView(status?.uplink);
  const standby = uplinkState?.state === "standby" ? uplinkState : null;

  return (
    <div className="flex shrink-0 items-center gap-[0.9rem] whitespace-nowrap">
      {recording ? (
        <span className="inline-flex items-center gap-[0.28rem] text-err">
          <span className="h-[0.5rem] w-[0.5rem] animate-pulse rounded-full bg-err" aria-hidden />
          <span className="text-[0.85rem] font-medium">{t("cockpit.shell.strip.rec")}</span>
        </span>
      ) : null}
      {standby ? (
        // A phone holds the uplink: this box only receives, so the kiosk must
        // not read as the screen that flies the drone.
        <span className="inline-flex items-center gap-[0.28rem] rounded-full bg-warn/15 px-[0.42rem] py-[0.08rem] text-warn">
          <span className="text-[0.85rem] font-medium">
            {t("wfb.uplink.stripStandby", { holder: standby.holder ?? t("wfb.uplink.aPhone") })}
          </span>
        </span>
      ) : null}
      <Item label={t("cockpit.shell.strip.pair")}>
        <span className={paired ? "text-ok" : "text-muted-foreground"}>
          {paired
            ? t("cockpit.shell.strip.bound")
            : stripAwaitingDrone(status)
              ? t("cockpit.shell.strip.awaitingDrone")
              : t("cockpit.shell.strip.none")}
        </span>
      </Item>
      <Item label={t("cockpit.shell.strip.temp")}>
        <span className={tempClass}>{fmtTemp(temp)}</span>
      </Item>
      <span className="text-[0.85rem] text-surface-foreground">
        <WallClock />
      </span>
      {stale ? <span className="text-[0.85rem] text-warn">{t("cockpit.shell.strip.stale")}</span> : null}
      <MoreZone status={status} />
    </div>
  );
}

export function StatusStrip() {
  const status = useStatusStore((s) => s.status);
  const stale = useStatusStore((s) => s.stale);
  const groundStation = usePilotTargetStore((s) => s.groundStation);

  return (
    <div
      className={cn(
        "relative flex shrink-0 items-center gap-[0.9rem] px-[0.75rem]",
        CHROME.stripHeight,
        "border-b border-border bg-surface/70",
        stale && "opacity-70",
      )}
    >
      {groundStation ? (
        <DronePickerButton className="touch-target flex min-w-0 max-w-[14rem] items-center gap-[0.35rem] rounded-md border border-border px-[0.6rem] text-[0.85rem] text-surface-foreground hover:bg-muted" />
      ) : null}
      <LinkZone link={status?.link} />
      <div className="flex-1" />
      <BoxZone status={status} stale={stale} />
    </div>
  );
}
