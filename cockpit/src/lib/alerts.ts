// The cockpit's alerts: the shared base rules (link, battery, GNSS, frozen
// video, uplink; `@/shared/hud/status-pill`) plus the cockpit's own RF link
// verdict, a follow that ended on its own, and a ground station whose controls
// fly no drone, each with its icon.

import type { LucideIcon } from "lucide-react";
import { BatteryLow, BatteryWarning, Crosshair, Gamepad2, KeyRound, RadioTower, Satellite, SignalZero, VideoOff, WifiOff } from "lucide-react";

import { linkDiagView } from "@/lib/link-diag";
import { preflightFailing, type PreflightCheck } from "@ados/web-shared/hud/preflight.ts";
import type { BatteryHealth, GsStatus, VehicleState } from "@/lib/types";
import type { PilotState } from "@ados/web-shared/hud/cockpit-frames.ts";
import { followStoppedText } from "@ados/web-shared/hud/follow-words.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { baseAlerts, controllerLost, pilotFailsafe, sortAlerts, type BaseAlert, type BaseAlertInputs } from "@ados/web-shared/hud/status-pill.ts";

export interface CockpitAlert extends BaseAlert {
  icon: LucideIcon;
}

export interface AlertInputs extends BaseAlertInputs {
  status: GsStatus | null;
  telemetry: VehicleState | null;
  battery: BatteryHealth | null;
  /** The reason of a `follow.stopped` still worth telling, else null. */
  followStopped?: string | null;
  /** Why the controls reach no drone of the fleet (a refusal code), or null. */
  targetBlock?: string | null;
}

const ICONS: Readonly<Record<string, LucideIcon>> = {
  link_lost: SignalZero,
  link_stale: SignalZero,
  batt_crit: BatteryWarning,
  batt_low: BatteryLow,
  gps_no_3d: Satellite,
  video_frozen: VideoOff,
  uplink: WifiOff,
  gs_repairing: KeyRound,
  fleet_slot_pending: RadioTower,
  fleet_slot_failed: RadioTower,
};

export function computeAlerts(i: AlertInputs): CockpitAlert[] {
  const out: CockpitAlert[] = baseAlerts(i).map((a) => ({ ...a, icon: ICONS[a.id] ?? BatteryWarning }));
  const rf = linkDiagView(i.status?.link?.link_diag);
  // While the ground station is already re-pairing the mis-keyed drone, its
  // "re-pair the drone" hint asks for what is under way: the re-pair alert
  // speaks for the key mismatch instead.
  const repairing = out.some((a) => a.id === "gs_repairing");
  if (rf?.actionable && !(repairing && i.status?.link?.link_diag === "mis_keyed")) {
    out.push({ id: "rf", level: "warning", title: rf.title, detail: rf.hint, icon: rf.icon });
  }
  if (i.followStopped) {
    out.push({ id: "follow_stopped", level: "warning", title: followStoppedText(i.followStopped), icon: Crosshair });
  }
  if (i.targetBlock) {
    out.push({
      id: "no_target",
      level: "warning",
      title: specText("alert.no_target"),
      detail: refusalText(i.targetBlock),
      icon: Gamepad2,
    });
  }
  return sortAlerts(out);
}

/** The pill inputs the cockpit feeds the shared status-pill rules beyond its
 *  alerts: the pilot frame's age (null with no pilot state), whether the
 *  agent answered its last status poll, a lost controller, a mission stall,
 *  and on the ground the pre-flight checklist's failing items. */
export function pillWiring(i: {
  pilot: { at: number; data: PilotState } | null;
  nowMs: number;
  /** The last status poll failed. */
  statusStale: boolean;
  armed: boolean | undefined;
  checks: readonly PreflightCheck[];
  alerts: readonly BaseAlert[];
}): {
  pilotAgeMs: number | null;
  agentReachable: boolean;
  controllerLost: boolean;
  preflightFailing: { id: string; label: string }[];
  fcFailsafe: boolean;
  failsafeCause: string | null;
  setupAbort: string | null;
  missionStall: PilotState["missionStall"];
} {
  return {
    pilotAgeMs: i.pilot ? Math.max(0, i.nowMs - i.pilot.at) : null,
    agentReachable: !i.statusStale,
    controllerLost: controllerLost(i.pilot?.data ?? null),
    ...pilotFailsafe(i.pilot?.data ?? null),
    setupAbort: i.pilot?.data.setupAbort ?? null,
    missionStall: i.pilot?.data.missionStall ?? null,
    // Unknown arm state (FC link down) counts as possibly airborne.
    preflightFailing: preflightFailing(i.checks, i.alerts, i.armed),
  };
}
