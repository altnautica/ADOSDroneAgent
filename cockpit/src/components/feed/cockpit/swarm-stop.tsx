// Stop swarm in the top bar, on a node that is in a swarm. One press sends the
// latched stop and a Pause to every drone this node reaches, with no arming and
// no dialog, and opens the result: one line per slot that reads stopped only
// once that drone is shown to have stopped. Resume swarm is the only thing that
// clears the stop, and it asks first.

import { useEffect, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { CircleCheck, CircleHelp, ListChecks, Loader2, OctagonPause } from "lucide-react";

import { Dialog } from "@/components/ui/dialog";
import { Overlay } from "@/components/ui/overlay";
import { useNow } from "@/hooks/use-now";
import { popoverStyle, severityColor } from "@/lib/chrome-tokens";
import { HIT_AREA } from "@/lib/flight-layout";
import { inSwarm } from "@/lib/swarm-stop";
import { useChromeScale } from "@/lib/ui-scale";
import { isDemoMode } from "@/lib/utils";
import { swarmVerdicts, useSwarmStopStore } from "@/stores/swarm-stop-store";
import { toast } from "@ados/web-shared/api/toast.ts";
import { severityTextColor } from "@ados/web-shared/hud/status-pill.ts";
import type { SlotStopReason } from "@ados/web-shared/hud/swarm-stop.ts";
import { pollLoop } from "@ados/web-shared/poll-loop.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { useNodeIdentity } from "@ados/web-shared/use-profile.ts";

/** The swarm bus beacons twice a second; the bar needs that only while a stop
 *  is being checked. */
const POLL_MS = 2000;
const POLL_STOPPED_MS = 500;
const PANEL_WIDTH_PX = 320;

const REASON_KEY = {
  silent: "cockpit.swarmStop.reason.silent",
  not_latched: "cockpit.swarmStop.reason.notLatched",
  resumed: "cockpit.swarmStop.reason.resumed",
  pause_failed: "cockpit.swarmStop.reason.pauseFailed",
  pause_no_answer: "cockpit.swarmStop.reason.pauseNoAnswer",
  pause_not_sent: "cockpit.swarmStop.reason.pauseNotSent",
} as const satisfies Record<SlotStopReason, string>;

const STATE = {
  confirmed: { key: "cockpit.swarmStop.state.confirmed", color: severityColor("ok"), Icon: CircleCheck },
  waiting: { key: "cockpit.swarmStop.state.waiting", color: undefined, Icon: Loader2 },
  not_confirmed: { key: "cockpit.swarmStop.state.notConfirmed", color: severityTextColor("critical"), Icon: CircleHelp },
} as const;

function useSwarmPoll(): void {
  const profile = useNodeIdentity().profile;
  const flies = profile === "ground_station" || profile === "drone";
  useEffect(() => {
    if (!flies || isDemoMode()) return;
    return pollLoop(
      (signal) => useSwarmStopStore.getState().refresh(signal),
      () => {
        const { run, view } = useSwarmStopStore.getState();
        return run !== null || view?.held?.latched ? POLL_STOPPED_MS : POLL_MS;
      },
    );
  }, [flies]);
}

export function SwarmStopButton({ compact }: { compact: boolean }) {
  const { t } = useTranslation();
  useSwarmPoll();
  const groundStation = useNodeIdentity().profile === "ground_station";
  const shown = useSwarmStopStore((s) => s.run !== null || inSwarm(s.view));
  const details = useSwarmStopStore((s) => s.run !== null || s.view?.held?.latched === true);
  const [rect, setRect] = useState<DOMRect | null>(null);
  if (!shown) return null;

  const label = t("cockpit.swarmStop.button");
  const button = cn(
    HIT_AREA,
    "flex h-[var(--fs-control)] shrink-0 items-center justify-center gap-[6px] rounded-[var(--fs-radius-sm)] hover:bg-white/10",
  );
  return (
    <span className="flex shrink-0 items-center" data-zone="swarm_stop">
      <button
        type="button"
        onClick={(e) => {
          void useSwarmStopStore.getState().stop(groundStation);
          setRect(e.currentTarget.getBoundingClientRect());
        }}
        title={t("cockpit.swarmStop.hint")}
        aria-label={label}
        data-testid="swarm-stop"
        className={cn(button, "border border-[var(--fs-border)] font-semibold", compact ? "w-[44px]" : "px-[10px]")}
      >
        <OctagonPause className="chrome-icon" aria-hidden />
        {compact ? null : label}
      </button>
      {details ? (
        <button
          type="button"
          onClick={(e) => setRect(rect ? null : e.currentTarget.getBoundingClientRect())}
          aria-label={t("cockpit.swarmStop.details")}
          aria-expanded={rect !== null}
          data-testid="swarm-stop-details"
          className={cn(button, "w-[44px]")}
        >
          <ListChecks className="chrome-icon" aria-hidden />
        </button>
      ) : null}
      {rect ? <SwarmStopPanel rect={rect} groundStation={groundStation} onClose={() => setRect(null)} /> : null}
    </span>
  );
}

function SwarmStopPanel({ rect, groundStation, onClose }: { rect: DOMRect; groundStation: boolean; onClose: () => void }) {
  const { t } = useTranslation();
  const titleId = useId();
  const scale = useChromeScale();
  const now = useNow(500);
  const state = useSwarmStopStore();
  const [asking, setAsking] = useState(false);
  const rows = swarmVerdicts(state, now);
  const confirmed = rows.filter((r) => r.verdict.state === "confirmed").length;
  const place = popoverStyle(rect, PANEL_WIDTH_PX, scale, "right");

  async function resume() {
    const { failure, handedBack, refused } = await state.resume(groundStation);
    if (failure !== null) {
      toast.err(t("cockpit.swarmStop.resumeFailed", { reason: failure }));
      return;
    }
    if (refused.length === 0) {
      toast.ok(t("cockpit.swarmStop.resumed", { done: handedBack, total: handedBack }));
      return;
    }
    toast.info(
      t("cockpit.swarmStop.resumed", { done: handedBack, total: handedBack + refused.length }),
      refused
        .map((r) => `${t("cockpit.swarmStop.slot", { slot: r.slot })}: ${r.reason ?? t("cockpit.swarmStop.noPath")}`)
        .join(" · "),
    );
  }

  return (
    <Overlay
      onDismiss={onClose}
      labelledBy={titleId}
      scrim="clear"
      panelClassName="chrome-panel chrome-bar-text overflow-y-auto p-[10px]"
      panelStyle={{ ...place.panel, maxHeight: place.maxHeight }}
    >
      <div className="flex flex-col gap-[8px]" data-testid="swarm-stop-panel">
        <h2 id={titleId} className="font-semibold">
          {t("cockpit.swarmStop.title")}
        </h2>
        <p role="status">{t("cockpit.swarmStop.summary", { confirmed, total: rows.length })}</p>
        {state.run?.onAir === false ? (
          <p style={{ color: severityTextColor("warning") }}>{t("cockpit.swarmStop.notOnAir")}</p>
        ) : null}
        <ul className="flex flex-col gap-[6px]">
          {rows.map(({ slot, verdict }) => {
            const { key, color, Icon } = STATE[verdict.state];
            const name = t("cockpit.swarmStop.slot", { slot: slot.slot });
            return (
              <li key={slot.slot} data-testid={`swarm-stop-slot-${slot.slot}`} data-state={verdict.state}>
                <div className="flex items-center justify-between gap-[8px]">
                  <span className="min-w-0 truncate">
                    {slot.self ? t("cockpit.swarmStop.thisDrone", { slot: slot.slot }) : slot.deviceId ? `${name} · ${slot.deviceId}` : name}
                  </span>
                  <span className="flex shrink-0 items-center gap-[6px] font-semibold" style={{ color }}>
                    <Icon className={cn("chrome-icon", verdict.state === "waiting" && "animate-spin motion-reduce:animate-none")} aria-hidden />
                    {t(key)}
                  </span>
                </div>
                {verdict.reason ? (
                  <div className="chrome-dim">{t(REASON_KEY[verdict.reason], { detail: verdict.detail ?? "" })}</div>
                ) : null}
              </li>
            );
          })}
        </ul>
        <button
          type="button"
          onClick={() => setAsking(true)}
          data-testid="swarm-resume"
          className="flex min-h-[48px] items-center justify-center rounded-[var(--fs-radius-sm)] border border-[var(--fs-border)] px-[10px] hover:bg-white/10"
        >
          {t("cockpit.swarmStop.resume")}
        </button>
      </div>
      {asking ? (
        <Dialog
          title={t("cockpit.swarmStop.resumeTitle")}
          onDismiss={() => setAsking(false)}
          initialFocus="dismiss"
          dismiss={
            <button type="button" onClick={() => setAsking(false)} className="touch-target rounded-lg px-[0.9rem] text-[0.85rem] text-muted-foreground hover:text-foreground">
              {t("cockpit.swarmStop.cancel")}
            </button>
          }
          confirm={
            <button
              type="button"
              data-testid="swarm-resume-confirm"
              onClick={() => {
                setAsking(false);
                void resume();
              }}
              className="touch-target rounded-lg border border-warn bg-warn/20 px-[0.9rem] text-[0.85rem] font-semibold text-foreground"
            >
              {t("cockpit.swarmStop.resume")}
            </button>
          }
        >
          {t("cockpit.swarmStop.resumeBody")}
        </Dialog>
      ) : null}
    </Overlay>
  );
}
