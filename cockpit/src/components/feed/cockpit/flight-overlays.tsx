// The flow overlays over the video: a running launch sequence with its
// Abort (and, on a supervised lift-off, what it is doing on the ground in
// the pilot's words), the 3 s handover banner, the "Centre sticks to take control" gate
// ring, "Sticks are with <surface>" with its hold-to-take-over, the link-loss
// countdown, the cancellable low-battery RTH countdown, and the persistent
// mission stall (Skip waypoint, Return, Land here; Land here only for a
// blocked return) with the stall's own banners hidden behind it, and the
// route-check report while the mission route is too tight. Voice prompts
// speak handovers, RTH, low battery, a stall, a detour round a blocked leg,
// a routed return, a skipped or unreachable waypoint and mission-state
// changes. They stack in
// the Feed's alert column, under the alert cards and above the layer chips,
// so none covers another. Everything here reads a fresh pilot frame only: a
// stalled pilot clears them all (the chip turns LINK instead). Sizes are CSS
// px; the column scales them by the class scale.

import { useEffect, useRef, useState } from "react";

import { RouteCheckCard } from "@/components/feed/cockpit/route-check-card";
import { HoldButton } from "@/components/ui/hold-button";
import { sticksElsewhere, useFreshPilot } from "@/hooks/use-pilot";
import { useNow } from "@/hooks/use-now";
import { bannerSeverity, holdMs, launchRunning, launchStepName, lowBatteryLine, visibleBanner, voicePrompt, type BannerSeverity } from "@/lib/cockpit-flow";
import { sendPilotAction, takePilotSession } from "@/lib/pilot-link";
import type { PilotState } from "@ados/web-shared/hud/cockpit-frames.ts";
import { linkLossLine } from "@ados/web-shared/hud/link-loss.ts";
import { launchLiftoffLine } from "@ados/web-shared/hud/liftoff.ts";
import { missionStallOverlay, stallShadowsBanner, type MissionStallButton } from "@ados/web-shared/hud/mission-stall.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { severityTextColor } from "@ados/web-shared/hud/status-pill.ts";
import { abortLaunch } from "@/stores/cockpit-ui-store";
import { useConfirmStore } from "@/stores/confirm-store";
import { speak } from "@/stores/voice-store";

/** A countdown banner's colours by its spec severity. */
const SEVERITY_CLASS: Record<BannerSeverity, string> = {
  ok: "border-ok bg-ok/85",
  warning: "border-warn bg-warn/85",
  critical: "border-err bg-err/85",
};

/** Send a stall overlay's action; a refusal or a timeout shows on the
 *  cockpit's ack line. */
function sendStallAction(b: MissionStallButton): void {
  void sendPilotAction(b.action).then((r) => {
    if (!r.ok) useConfirmStore.getState().setAck({ text: `${b.label}: ${refusalText(r.err)}`, kind: "err" });
  });
}

function GateRing({ progress }: { progress: number }) {
  const r = 26;
  const c = 2 * Math.PI * r;
  return (
    <div className="chrome-panel flex items-center gap-[10px] px-[14px] py-[6px]" role="status" data-testid="gate-ring">
      <svg width="64" height="64" viewBox="0 0 64 64" aria-hidden>
        <circle cx="32" cy="32" r={r} fill="none" stroke="currentColor" strokeOpacity="0.25" strokeWidth="6" />
        <circle
          cx="32"
          cy="32"
          r={r}
          fill="none"
          stroke="currentColor"
          strokeWidth="6"
          strokeDasharray={c}
          strokeDashoffset={c * (1 - Math.max(0, Math.min(1, progress)))}
          transform="rotate(-90 32 32)"
          className="text-primary"
        />
      </svg>
      <span className="text-[15px] font-semibold">{specText("flow.gate.centre_sticks")}</span>
    </div>
  );
}

export function FlightOverlays() {
  const pilot = useFreshPilot();
  const now = useNow(pilot?.banner || pilot?.rthCountdownS != null ? 250 : null);
  const [bannerSeen, setBannerSeen] = useState<{ key: string; at: number } | null>(null);
  const prev = useRef<PilotState | null>(null);

  // When a banner first appeared (from the ticking clock), adjusted while
  // rendering when the banner changes.
  const bannerKey = pilot?.banner ? `${pilot.banner.textKey}:${JSON.stringify(pilot.banner.args)}` : null;
  if (bannerKey === null ? bannerSeen !== null : bannerSeen?.key !== bannerKey) {
    setBannerSeen(bannerKey === null ? null : { key: bannerKey, at: now });
  }

  useEffect(() => {
    if (!pilot) return;
    const prompt = voicePrompt(prev.current, pilot);
    prev.current = pilot;
    if (prompt) speak(prompt);
  }, [pilot]);

  if (!pilot) return null;
  // The stall overlay carries the live countdown: its own banners stay
  // hidden while it shows.
  const banner = stallShadowsBanner(pilot.banner?.textKey, pilot.missionStall) ? null : visibleBanner(pilot.banner, bannerSeen?.at ?? now, now);
  const elsewhere = sticksElsewhere(pilot);
  const seq = launchRunning(pilot.sequence) ? pilot.sequence : null;
  const liftoffLine = launchLiftoffLine(seq);
  const stall = missionStallOverlay(pilot.missionStall);

  return (
    <div className="pointer-events-none flex w-full flex-col items-center gap-[8px] px-[8px] empty:hidden" data-testid="flight-overlays">
      {seq ? (
        <div
          role="status"
          data-testid="launch-sequence"
          className="chrome-panel pointer-events-auto flex items-center gap-[12px] px-[14px] py-[6px]"
        >
          <span className="flex flex-col">
            <span className="text-[15px] font-semibold">{specText("chip.taking_off", { step: launchStepName(seq.step) })}</span>
            {liftoffLine ? (
              <span className="text-[13px]" data-testid="launch-liftoff" data-phase={seq.liftoff?.phase}>
                <span className="font-semibold">{liftoffLine.status}</span>
                {liftoffLine.detail ? <span className="opacity-90"> · {liftoffLine.detail}</span> : null}
              </span>
            ) : null}
          </span>
          <button
            type="button"
            onClick={abortLaunch}
            data-testid="launch-abort"
            className="min-h-[48px] rounded-[var(--fs-radius-sm)] border border-err bg-err/20 px-[14px] text-[15px] font-semibold"
            style={{ color: severityTextColor("critical") }}
          >
            {specText("flow.launch.abort")}
          </button>
        </div>
      ) : null}
      {pilot.rthCountdownS !== null ? (
        <div
          role="alert"
          data-testid="low-battery-banner"
          data-severity={bannerSeverity("low_battery_rth")}
          className={`pointer-events-auto flex w-full max-w-[704px] items-center gap-[12px] rounded-[var(--fs-radius)] border px-[14px] py-[8px] text-on-status ${SEVERITY_CLASS[bannerSeverity("low_battery_rth")]}`}
        >
          <div className="flex-1">
            <div className="text-[16px] font-semibold">{lowBatteryLine(pilot.rthCountdownS, pilot.lowBatteryAction)}</div>
            <div className="text-[12px] opacity-90">{specText("flow.low_battery.cancel_warning")}</div>
          </div>
          <button
            type="button"
            onClick={() => void sendPilotAction("rth_cancel")}
            className="min-h-[48px] rounded-[var(--fs-radius-sm)] border border-on-status px-[14px] font-semibold"
          >
            {specText("flow.low_battery.cancel")}
          </button>
        </div>
      ) : null}
      {stall ? (
        <div
          role="alert"
          data-testid="mission-stall-banner"
          data-kind={stall.kind}
          data-severity={stall.severity}
          className={`pointer-events-auto flex w-full max-w-[704px] flex-wrap items-center gap-[12px] rounded-[var(--fs-radius)] border px-[14px] py-[8px] text-on-status ${SEVERITY_CLASS[stall.severity]}`}
        >
          <div className="min-w-[240px] flex-1 text-[16px] font-semibold">{stall.title}</div>
          <div className="flex gap-[8px]">
            {stall.actions.map((b) => (
              <button
                key={b.action}
                type="button"
                onClick={() => sendStallAction(b)}
                data-testid={`mission-stall-${b.action}`}
                className="min-h-[48px] rounded-[var(--fs-radius-sm)] border border-on-status px-[14px] font-semibold"
              >
                {b.label}
              </button>
            ))}
          </div>
        </div>
      ) : null}
      {pilot.linkLossInS !== null ? (
        <div
          role="alert"
          data-testid="link-loss-banner"
          data-severity={bannerSeverity("link_loss")}
          className={`rounded-[var(--fs-radius)] border px-[14px] py-[6px] text-[15px] font-semibold text-on-status ${SEVERITY_CLASS[bannerSeverity("link_loss")]}`}
        >
          {linkLossLine(pilot)}
        </div>
      ) : null}
      {pilot.routeCheck?.state === "infeasible" ? <RouteCheckCard check={pilot.routeCheck} className="chrome-panel pointer-events-auto w-full max-w-[704px]" /> : null}
      {banner ? (
        <div role="status" data-testid="handover-banner" className="chrome-panel w-full max-w-[704px] px-[14px] py-[8px] text-center text-[16px] font-semibold">
          {banner}
        </div>
      ) : null}
      {pilot.gate?.pending ? <GateRing progress={pilot.gate.progress} /> : null}
      {elsewhere ? (
        <div className="chrome-panel pointer-events-auto flex items-center gap-[10px] px-[12px] py-[6px]" data-testid="sticks-elsewhere">
          <span className="text-[14px]">{specText("flow.sticks_with", { label: elsewhere.label })}</span>
          <HoldButton holdMs={holdMs("take_control")} onFired={() => takePilotSession()} className="min-h-[48px]">
            {specText("flow.sticks_take_over")}
          </HoldButton>
        </div>
      ) : null}
    </div>
  );
}
