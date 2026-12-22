import { ChevronDown } from "lucide-react";
import { lazy, Suspense, useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, useNavigate } from "react-router-dom";

import { CountdownCard } from "@/components/panels/countdown-card";
import { PlaceCard } from "@/components/panels/place-card";
import { Button } from "@/components/ui/button";
import { ErrorBoundary } from "@ados/web-shared/error-boundary.tsx";
import { BATTERY_POLL_MS, useBatteryHealth } from "@/hooks/use-battery-health";
import { useConfig } from "@/hooks/use-config";
import { navPilot, useFlightChip } from "@/hooks/use-flight-chip";
import { HEARTBEAT_POLL_MS, useHeartbeat } from "@/hooks/use-heartbeat";
import { useNavStatusEverySecond } from "@/hooks/use-nav-status";
import { useNow } from "@/hooks/use-now";
import { PAIRING_POLL_MS, usePairingInfo } from "@/hooks/use-pairing";
import { useResource } from "@/hooks/use-resource";
import { SNAPSHOT_POLL_MS, useSnapshot } from "@/hooks/use-snapshot";
import { STATUS_POLL_MS, useStatus } from "@/hooks/use-status";
import { useVehicleLiveness } from "@/hooks/use-vehicle-liveness";
import { useVehicleTelemetry, VEHICLE_TELEMETRY_POLL_MS } from "@/hooks/use-vehicle-telemetry";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { chipTextColor } from "@/lib/chip-color";
import { countdownCard } from "@/lib/countdown-card";
import {
  airframeResetAlertId,
  batteryFixAlertId,
  freshNavFrames,
  homeAlerts,
  homeFollow,
  homePill,
  homeStatusLines,
  poseAgeText,
  sendFollowAction,
  type HomeFollow,
  type HomeFollowAction,
  type StatusFull,
} from "@/lib/home-status";
import { sendPilotAction } from "@/lib/pilot-action";
import { placeCard } from "@/lib/place-card";
import { buildTiles, type Tile, type TileId } from "@ados/web-shared/status-tiles.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { toastFromError } from "@ados/web-shared/api/toast.ts";
import { severityClasses } from "@ados/web-shared/format.ts";
import { useAlertSnooze, type AlertActions } from "@ados/web-shared/hud/alert-centre.ts";
import { BATTERY_FAILSAFE_FIX_KEY, BATTERY_FAILSAFE_FIX_STEP } from "@ados/web-shared/hud/battery-failsafe-fix.ts";
import { AIRFRAME_RESET_ACTION, AIRFRAME_RESET_KEY } from "@ados/web-shared/hud/liftoff.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { simClockLabel } from "@ados/web-shared/hud/sim-clock.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { chipFullHeadline } from "@ados/web-shared/hud/flight-state.ts";
import type { PilotState } from "@ados/web-shared/hud/cockpit-frames.ts";
import type { PillAlert } from "@ados/web-shared/hud/status-pill.ts";
import { useProfile } from "@ados/web-shared/use-profile.ts";
import { placeMargins } from "@ados/web-shared/place-class.ts";

// The alert drawer and the chip's blocking rows bring the alert rows, the setup
// client with its spec text and the Radix dialog; they load on first open.
const AlertDrawer = lazy(() => import("@/components/panels/alert-drawer").then((m) => ({ default: m.AlertDrawer })));
const BlockingRows = lazy(() => import("@/components/panels/alert-drawer").then((m) => ({ default: m.BlockingRows })));

const STATUS_FULL_POLL_MS = 5_000;
const AGL_LABEL = specText("agl.source.rangefinder");
const RESERVE_TITLE = specText("cockpit.battery.reserve");
const FOLLOW_LABEL = specText("follow.chip");

function StatusTile({ tile, isLoading }: { tile: Tile; isLoading: boolean }) {
  const Icon = tile.icon;
  const sev = severityClasses(tile.severity);

  return (
    <div
      data-card=""
      className="flex flex-col gap-1 rounded-lg border border-border bg-card p-3"
      title={tile.title}
    >
      <div className="flex items-center justify-between text-xs font-medium text-muted-foreground">
        <span className="inline-flex items-center gap-1.5">
          <Icon className={cn("h-3 w-3", sev.text)} />
          {tile.label}
        </span>
        <span className={cn("h-1.5 w-1.5 rounded-full", sev.dot)} />
      </div>
      <div className="break-words font-mono text-lg font-medium leading-tight">
        {isLoading ? "…" : tile.value}
      </div>
      <div className="break-words font-mono text-xs text-muted-foreground">
        {isLoading ? "—" : tile.sub}
      </div>
    </div>
  );
}

/** Who flies the aircraft now (the cockpit's flight-state chip). While
 *  readiness items block take-off the chip opens its detail: each blocking
 *  item as an alert row (its parameter table and fix), and "Warnings (n)",
 *  which opens the alert centre. */
function FlightChip({
  pilot,
  blocking,
  warnings,
  actions,
  onOpenAlerts,
}: {
  pilot: PilotState | null;
  blocking: readonly PillAlert[];
  warnings: number;
  actions: AlertActions;
  onOpenAlerts: () => void;
}) {
  const { t } = useTranslation();
  const chip = useFlightChip();
  const [open, setOpen] = useState(false);
  const detailId = useId();
  if (!chip) return null;
  // The face shows the blocking item's short title; screen readers get its
  // whole message.
  const fullText = specText("chip.full_text", { text: [chipFullHeadline(chip.text, pilot), ...chip.secondary.map((l) => l.text)].join(" · ") });
  const face = (
    <>
      <span className="min-w-0 truncate">{chip.text}</span>
      {blocking.length > 0 ? <ChevronDown aria-hidden className={cn("h-3 w-3 transition-transform", open && "rotate-180")} /> : null}
    </>
  );
  const faceClass = cn(
    "inline-flex items-center gap-1.5 max-w-full truncate rounded-full border px-2.5 py-0.5 font-mono font-semibold",
    chip.dim && "opacity-60",
  );
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs" aria-label={t("home.flightState")}>
        {blocking.length > 0 ? (
          <button
            type="button"
            onClick={() => setOpen(!open)}
            aria-expanded={open}
            aria-controls={detailId}
            className={cn(faceClass, "max-md:min-h-11")}
            style={{ color: chipTextColor(chip.color), borderColor: chip.color }}
            aria-label={fullText}
            data-testid="flight-chip"
          >
            {face}
          </button>
        ) : (
          <span className={faceClass} style={{ color: chipTextColor(chip.color), borderColor: chip.color }} aria-label={fullText} role="status" data-testid="flight-chip">
            {face}
          </span>
        )}
        {chip.secondary.map((l) => (
          <span key={l.text} className="max-w-full truncate font-mono" style={{ color: chipTextColor(l.color) }}>
            {l.text}
          </span>
        ))}
      </div>
      {open && blocking.length > 0 ? (
        <div id={detailId} className="rounded-lg border border-border bg-card p-2 text-sm" data-testid="flight-chip-detail">
          <div className="px-1 text-xs font-medium text-muted-foreground">{t("alerts.chip.blocking")}</div>
          <ErrorBoundary>
            <Suspense fallback={null}>
              <BlockingRows alerts={blocking} actions={actions} />
            </Suspense>
          </ErrorBoundary>
          {warnings > 0 ? (
            <button type="button" onClick={onOpenAlerts} className="min-h-9 px-1 text-left underline max-md:min-h-11" data-testid="flight-chip-warnings">
              {t("alerts.chip.warnings", { count: warnings })}
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

const PILL_TONE = {
  ok: "border-ok/50 text-ok",
  warning: "border-warn/60 text-warn",
  critical: "border-destructive/60 text-destructive",
} as const;

/** The follow phase word, the subject source when it is the phone or a
 *  prediction, the follow height lowered under leaves (its reason as the
 *  tooltip) and the overhead clearance ahead while each applies, and
 *  while follow holds for the operator the waiting prompt with the actions
 *  this card offers: resume and stop, written to the follow-me config. */
export function FollowStatus({ follow }: { follow: HomeFollow }) {
  const [busy, setBusy] = useState(false);
  async function run(a: HomeFollowAction) {
    setBusy(true);
    try {
      await sendFollowAction(a, follow.resumeSeq);
    } catch (err) {
      toastFromError(err);
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="flex flex-col gap-1" data-testid="follow-status">
      <span className="font-mono" style={{ color: chipTextColor(`var(--hud-${follow.tone})`) }}>
        {FOLLOW_LABEL} {follow.word}
      </span>
      {follow.source ? (
        <span className="font-mono text-warn" data-testid="follow-subject-source">
          {follow.source}
        </span>
      ) : null}
      {follow.height ? (
        <span className="font-mono text-warn" title={follow.height.reason ?? undefined} data-testid="follow-height-lowered">
          {follow.height.text}
        </span>
      ) : null}
      {follow.overhead ? (
        <span className="font-mono text-muted-foreground" data-testid="follow-overhead-ahead">
          {follow.overhead}
        </span>
      ) : null}
      {follow.prompt ? (
        <div role="alert" className="flex flex-col gap-1.5 rounded-md border border-destructive/60 p-2" data-testid="follow-prompt">
          <span className="font-medium text-destructive">{follow.prompt}</span>
          {follow.body ? <span className="text-muted-foreground">{follow.body}</span> : null}
          {follow.actions.length > 0 ? (
            <div className="flex flex-wrap gap-2">
              {follow.actions.map((a) => (
                <Button
                  key={a}
                  size="sm"
                  variant={a === "stop" ? "destructive" : "default"}
                  disabled={busy}
                  onClick={() => void run(a)}
                >
                  {specText(`follow.prompt.action.${a}`)}
                </Button>
              ))}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

/** The countdown card (the pilot's banner, a low-battery return, a mission
 *  stall, each with its actions), the place card (the place-class picker, the
 *  Confined badge and the route check), the cockpit's status pill and its
 *  alert list, plus the link-loss, AGL, sticks, time-to-reserve and follow
 *  lines, with the follow prompt's resume and stop. */
export function VehicleStatus() {
  const nav = useNavStatusEverySecond();
  const heartbeat = useHeartbeat();
  const tel = useVehicleTelemetry();
  const config = useConfig();
  const battery = useBatteryHealth();
  const statusFull = useResource<StatusFull>("status-full", "/api/status/full", STATUS_FULL_POLL_MS);
  const now = useNow();
  const liveness = useVehicleLiveness(tel, VEHICLE_TELEMETRY_POLL_MS, now);
  // The pill reads the kept pilot frame: its age turns it into one
  // "not answering" item.
  const pilot = useMemo(() => navPilot(nav.data), [nav.data]);
  const inputs = {
    pilot,
    telemetry: tel.data ?? null,
    battery: battery.data ?? null,
    status: statusFull.data ?? null,
    live: liveness.live,
    msSinceLive: liveness.msSinceLive,
    armedAtLastLive: liveness.armedAtLastLive,
    pilotAgeMs: nav.data?.pilot && pilot ? Math.max(0, now - nav.dataUpdatedAt) + (nav.data.pilot.age_ms ?? 0) : null,
    agentReachable: !heartbeat.isError,
  };
  // The lines are live values: each reads only a source that is still live,
  // and the pilot, follow and nav frames only while fresh.
  const fresh = freshNavFrames(nav.data, nav.dataUpdatedAt, now);
  const liveTelemetry = liveData(tel, VEHICLE_TELEMETRY_POLL_MS, now) ?? null;
  const homeInputs = { ...inputs, nav: fresh.nav, armSources: { pilot: fresh.pilot, telemetry: liveTelemetry } };
  const all = homeAlerts(homeInputs);
  // Keys prune only while the pilot frame and the agent answer: a stale
  // frame drops its items without their conditions having cleared.
  const { snoozed, setSnoozed } = useAlertSnooze(all, !all.some((a) => a.id === "pilot_not_answering" || a.id === "agent_unreachable"));
  const pill = homePill(homeInputs, snoozed, all);
  const [alertsOpen, setAlertsOpen] = useState(false);
  const [alertsLoaded, setAlertsLoaded] = useState(false);
  if (alertsOpen && !alertsLoaded) setAlertsLoaded(true);
  const alertsTitleId = useId();
  const navigate = useNavigate();
  const profile = useProfile();
  const fixAlertId = batteryFixAlertId({ pilot: fresh.pilot, telemetry: liveTelemetry });
  const resetAlertId = airframeResetAlertId({ pilot: fresh.pilot, telemetry: liveTelemetry });
  const [resetRefusal, setResetRefusal] = useState<string | null>(null);
  const resetAirframe = () => {
    setResetRefusal(null);
    void sendPilotAction(AIRFRAME_RESET_ACTION).then((r) =>
      setResetRefusal(r.ok ? null : `${specText(AIRFRAME_RESET_KEY)}: ${refusalText(r.err)}`),
    );
  };
  const poseAge = poseAgeText(fresh.nav);
  const follow = homeFollow(fresh.follow, fresh.pilot);
  const lines = homeStatusLines({
    ...inputs,
    pilot: fresh.pilot,
    follow: fresh.follow,
    telemetry: liveTelemetry,
    battery: liveData(battery, BATTERY_POLL_MS, now) ?? null,
  });
  const card = countdownCard(fresh.pilot, inputs.pilotAgeMs ?? 0, now);
  const place = placeCard(fresh.pilot, placeMargins(config.data));
  const go = (path: string) => {
    setAlertsOpen(false);
    navigate(path);
  };
  // A ground station has no setup engine of its own: setup fixes read as a
  // hint. The dashboard has no parameter editor.
  const actions: AlertActions = {
    openSetup:
      profile === "ground_station"
        ? null
        : (step) => go(step ? `/settings/aircraft-setup?step=${encodeURIComponent(step)}` : "/settings/aircraft-setup"),
    openSettings: (section) => go(`/settings/${section}`),
    openParameters: null,
    extra: (a) =>
      a.id === fixAlertId ? (
        <Link
          to="/settings/aircraft-setup"
          onClick={() => {
            // The setup page's stream shows the step's result.
            void Promise.all([import("@ados/web-shared/setup-wizard/client.ts"), import("@ados/web-shared/setup-wizard/transport.ts")])
              .then(([m, t]) =>
                m.rerunStep(t.pageSetupTransport, BATTERY_FAILSAFE_FIX_STEP.wizard, BATTERY_FAILSAFE_FIX_STEP.step),
              )
              .catch(() => undefined);
          }}
          data-testid="status-fix-battery-failsafe"
          className="inline-flex min-h-9 items-center font-semibold underline max-md:min-h-11"
        >
          {specText(BATTERY_FAILSAFE_FIX_KEY)}
        </Link>
      ) : a.id === resetAlertId ? (
        <button
          type="button"
          onClick={resetAirframe}
          data-testid="status-airframe-reset"
          className="inline-flex min-h-9 items-center font-semibold underline max-md:min-h-11"
        >
          {specText(AIRFRAME_RESET_KEY)}
        </button>
      ) : null,
  };
  const blocking = all.filter((a) => a.source === "pilot_readiness" && a.severity === "critical");
  return (
    <div className="flex flex-col gap-1 text-xs" data-testid="vehicle-status">
      <FlightChip
        pilot={pilot}
        blocking={blocking}
        warnings={pill.alerts.filter((a) => a.severity === "warning").length}
        actions={actions}
        onOpenAlerts={() => setAlertsOpen(true)}
      />
      {card ? <CountdownCard card={card} send={sendPilotAction} /> : null}
      {place ? <PlaceCard card={place} send={sendPilotAction} /> : null}
      {fresh.pilot?.simClock ? (
        // A run on a simulator's clock never reads as real time.
        <span
          data-testid="sim-clock"
          className="self-start rounded border border-warn px-1.5 font-semibold tabular-nums text-warn"
        >
          {simClockLabel(fresh.pilot.simClock)}
        </span>
      ) : null}
      <button
        type="button"
        onClick={() => setAlertsOpen(true)}
        aria-haspopup="dialog"
        className={cn(
          "inline-flex max-w-full items-center gap-1.5 self-start rounded-full border px-2.5 py-0.5 font-medium max-md:min-h-11",
          PILL_TONE[pill.severity],
        )}
        data-severity={pill.severity}
        data-testid="status-pill"
      >
        <span className="truncate">{pill.text}</span>
        {all.length > 0 ? <ChevronDown aria-hidden className="h-3 w-3 -rotate-90" /> : null}
      </button>
      {resetRefusal ? (
        <span role="status" data-testid="status-airframe-reset-refusal" className="mt-1 block text-destructive">
          {resetRefusal}
        </span>
      ) : null}
      {alertsLoaded ? (
        <ErrorBoundary>
          <Suspense fallback={null}>
            <AlertDrawer
              open={alertsOpen}
              onOpenChange={setAlertsOpen}
              alerts={all}
              snoozed={snoozed}
              onSnooze={setSnoozed}
              actions={actions}
              titleId={alertsTitleId}
            />
          </Suspense>
        </ErrorBoundary>
      ) : null}
      <div className="flex flex-wrap items-center gap-x-4 gap-y-0.5 font-mono text-muted-foreground">
        {lines.linkLoss ? <span className="text-warn">{lines.linkLoss}</span> : null}
        {lines.agl ? (
          <span>
            {AGL_LABEL} {lines.agl.text}
            {lines.agl.mark ? <span className="ml-1 text-warn">{lines.agl.mark}</span> : null}
          </span>
        ) : null}
        {lines.sticks ? <span>{lines.sticks}</span> : null}
        {lines.sensing ? <span data-testid="status-sensing">{lines.sensing}</span> : null}
        {lines.goal ? <span data-testid="status-goal-kind">{lines.goal}</span> : null}
        {lines.movers ? <span data-testid="status-movers">{lines.movers}</span> : null}
        {poseAge ? <span data-testid="pose-age">{poseAge}</span> : null}
        {lines.timeToReserve ? (
          <span title={RESERVE_TITLE}>{lines.timeToReserve}</span>
        ) : null}
      </div>
      {follow ? <FollowStatus follow={follow} /> : null}
    </div>
  );
}

/** The node's one-glance status row; `hide` drops the tiles that name parts
 *  this profile does not have. */
export function StatusTiles({ hide = [] }: { hide?: readonly TileId[] }) {
  const snap = useSnapshot();
  const status = useStatus();
  const heartbeat = useHeartbeat();
  const pairing = usePairingInfo();
  const now = useNow();
  const isLoading = snap.isLoading && !snap.data;
  // Each tile's source shows only while live; a failed or late read dashes it.
  const hb = liveData(heartbeat, HEARTBEAT_POLL_MS, now);
  const ts = buildTiles({
    snapshot: liveData(snap, SNAPSHOT_POLL_MS, now),
    status: liveData(status, STATUS_POLL_MS, now),
    fcVariant: hb?.fcVariant,
    fcReachable: hb?.fcReachable,
    remote: hb?.remote_access,
    pairing: liveData(pairing, PAIRING_POLL_MS, now),
  }).filter((tile) => !hide.includes(tile.id));

  return (
    <div className="flex flex-wrap gap-3 [&>*]:min-w-0 [&>*]:flex-[1_1_9rem]">
      {ts.map((t) => (
        <StatusTile key={t.id} tile={t} isLoading={isLoading} />
      ))}
    </div>
  );
}
