import { BatteryLow, BatteryWarning, KeyRound, RadioTower, Satellite, SignalZero, VideoOff, WifiOff } from "lucide-react";
import { describe, expect, it } from "vitest";

import { droneStatusFromFull } from "@/lib/api";
import { computeAlerts, pillWiring, type AlertInputs } from "@/lib/alerts";
import type { StatusFull } from "@ados/web-shared/agent-api.generated.ts";
import type { PilotState } from "@ados/web-shared/hud/cockpit-frames.ts";
import { pillAlerts } from "@ados/web-shared/hud/status-pill.ts";

function inputs(over: Partial<AlertInputs> = {}): AlertInputs {
  return { status: null, telemetry: null, battery: null, msSinceLive: 0, video: "live", ...over };
}

describe("cockpit alerts", () => {
  it("carry the shared rules' ids, each with its icon, worst first", () => {
    const alerts = computeAlerts(
      inputs({
        telemetry: { armed: true, battery: { voltage: 14, current: null, remaining: 5, temperature: null }, gps: { fix_type: 2, satellites: 5, eph: null, epv: null } },
        video: "frozen",
        status: { network: { uplink_type: "wifi", uplink_reachable: false } } as AlertInputs["status"],
      }),
    );
    expect(alerts.map((a) => [a.id, a.level, a.icon])).toEqual([
      ["batt_crit", "critical", BatteryWarning],
      ["gps_no_3d", "warning", Satellite],
      ["video_frozen", "warning", VideoOff],
      ["uplink", "advisory", WifiOff],
    ]);
    expect(computeAlerts(inputs({ telemetry: { armed: true }, msSinceLive: 12_000 }))[0]).toMatchObject({ id: "link_lost", icon: SignalZero });
    expect(
      computeAlerts(inputs({ telemetry: { battery: { voltage: 15, current: null, remaining: 18, temperature: null } } }))[0],
    ).toMatchObject({ id: "batt_low", icon: BatteryLow });
  });

  it("names the re-pair instead of asking for one while the ground station re-pairs a mis-keyed drone", () => {
    const status = (pair_rearm: unknown) => ({ link: { link_diag: "mis_keyed", pair_rearm } }) as AlertInputs["status"];
    expect(computeAlerts(inputs({ status: status({ cause: "mis_keyed", active: true }) })).map((a) => [a.id, a.icon])).toEqual([
      ["gs_repairing", KeyRound],
    ]);
    expect(computeAlerts(inputs({ status: status(null) })).map((a) => a.id)).toEqual(["rf"]);
  });

  it("raises no RF alert when the drone simply hears no ground station", () => {
    const status = { link: { link_diag: "no_peer" } } as AlertInputs["status"];
    expect(computeAlerts(inputs({ status })).map((a) => a.id)).not.toContain("rf");
  });

  it("raises a follow that ended on its own as a warning naming why", () => {
    expect(computeAlerts(inputs({ followStopped: "link-loss" })).map((a) => [a.id, a.level, a.title])).toEqual([
      ["follow_stopped", "warning", "Follow stopped: Link to the drone lost"],
    ]);
  });

  it("tells a drone's operator its delivered fleet slot applies after landing", () => {
    const full = (outcome: string) =>
      ({ radio: {}, radioFleetApply: { outcome, fleetId: 7, fleetSlot: 3, unit: "ados-wfb-drone" } }) as unknown as StatusFull;
    expect(computeAlerts(inputs({ status: droneStatusFromFull(full("deferred_armed"), null) })).map((a) => [a.id, a.level, a.title, a.icon])).toEqual([
      ["fleet_slot_pending", "advisory", "New fleet slot 3 applies after landing.", RadioTower],
    ]);
    expect(computeAlerts(inputs({ status: droneStatusFromFull(full("restart_failed"), null) })).map((a) => a.id)).toEqual(["fleet_slot_failed"]);
    expect(computeAlerts(inputs({ status: droneStatusFromFull(full("applied"), null) }))).toEqual([]);
  });
});

describe("the status pill's pilot, agent, controller and pre-flight inputs", () => {
  const pilot = (over: Partial<PilotState> = {}) => ({ at: 1000, data: { holdReason: null, armed: false, landed: true, ...over } as PilotState });
  const checks = [
    { id: "link", label: "Vehicle link fresh", fail: "Vehicle link not fresh", ok: false },
    { id: "gps", label: "GPS fix 3D or better", fail: "GPS fix below 3D", ok: false },
    { id: "home", label: "Home position set", fail: "Home position not set", ok: false },
    { id: "battery", label: "Battery above the low band", fail: "Battery in the low band", ok: true },
  ];
  const base = { pilot: pilot(), nowMs: 1500, statusStale: false, armed: false, checks, alerts: [] };

  it("passes the pilot frame's age, null with no pilot state", () => {
    expect(pillWiring(base).pilotAgeMs).toBe(500);
    expect(pillWiring({ ...base, pilot: null }).pilotAgeMs).toBeNull();
  });

  it("never reads OK with no pilot state, and drops a stale frame's readiness", () => {
    const readiness = [{ id: "position", ok: false, severity: "block" as const, msg: "No position estimate" }];
    const none = pillAlerts({ alerts: [], readiness, prearm: undefined, storagePct: null, ...pillWiring({ ...base, pilot: null, checks: [] }) });
    expect(none.map((a) => a.id)).toEqual(["pilot_not_answering"]);
    const stale = pillAlerts({ alerts: [], readiness, prearm: undefined, storagePct: null, ...pillWiring({ ...base, nowMs: 3000, checks: [] }) });
    expect(stale.map((a) => a.id)).toEqual(["pilot_not_answering"]);
  });

  it("raises the FC failsafe from a fresh pilot state only", () => {
    const failsafe = { ...base, pilot: pilot({ fcFailsafe: true, failsafeCause: "fc" }), checks: [] };
    const fresh = pillAlerts({ alerts: [], readiness: [], prearm: undefined, storagePct: null, ...pillWiring(failsafe) });
    expect(fresh.map((a) => [a.id, a.severity, a.text])).toEqual([["failsafe", "critical", "Failsafe: flight controller"]]);
    const stale = pillAlerts({ alerts: [], readiness: [], prearm: undefined, storagePct: null, ...pillWiring({ ...failsafe, nowMs: 3000 }) });
    expect(stale.map((a) => a.id)).toEqual(["pilot_not_answering"]);
  });

  it("says why the setup wizard aborted from a fresh pilot state only", () => {
    const aborted = { ...base, pilot: pilot({ setupAbort: "setup.blocker.aborted_wind" }), checks: [] };
    const fresh = pillAlerts({ alerts: [], readiness: [], prearm: undefined, storagePct: null, ...pillWiring(aborted) });
    expect(fresh.map((a) => [a.id, a.severity, a.text])).toEqual([["setup_abort", "warning", "Aborted: wind above 8 m/s"]]);
    const stale = pillAlerts({ alerts: [], readiness: [], prearm: undefined, storagePct: null, ...pillWiring({ ...aborted, nowMs: 3000 }) });
    expect(stale.map((a) => a.id)).toEqual(["pilot_not_answering"]);
  });

  it("raises a mission stall from a fresh pilot state only", () => {
    const missionStall = { kind: "mission" as const, seq: 3, wpLabel: "3", sinceMs: 0, skipInS: 32.5, returnInS: null, windowS: 15 };
    const stalled = { ...base, pilot: pilot({ missionStall }), checks: [] };
    const fresh = pillAlerts({ alerts: [], readiness: [], prearm: undefined, storagePct: null, ...pillWiring(stalled) });
    expect(fresh.map((a) => [a.id, a.severity, a.text])).toEqual([["mission_stall", "critical", "No progress to waypoint 3 for 15 s · Skipping in 33 s"]]);
    const stale = pillAlerts({ alerts: [], readiness: [], prearm: undefined, storagePct: null, ...pillWiring({ ...stalled, nowMs: 3000 }) });
    expect(stale.map((a) => a.id)).toEqual(["pilot_not_answering"]);
  });

  it("calls the agent unreachable while its status poll fails", () => {
    expect(pillWiring(base).agentReachable).toBe(true);
    expect(pillWiring({ ...base, statusStale: true }).agentReachable).toBe(false);
  });

  it("raises a lost controller only in the air", () => {
    expect(pillWiring({ ...base, pilot: pilot({ holdReason: "controller-lost", armed: true, landed: false }) }).controllerLost).toBe(true);
    expect(pillWiring({ ...base, pilot: pilot({ holdReason: "controller-lost" }) }).controllerLost).toBe(false);
  });

  it("lists failing pre-flight items on the ground only, never twice", () => {
    expect(pillWiring(base).preflightFailing.map((c) => c.id)).toEqual(["link", "gps", "home"]);
    const covered = pillWiring({ ...base, alerts: [{ id: "link_lost", level: "critical", title: "Link lost" }, { id: "gps_no_3d", level: "warning", title: "No 3D fix" }] });
    expect(covered.preflightFailing.map((c) => c.id)).toEqual(["home"]);
    expect(pillWiring({ ...base, armed: true }).preflightFailing).toEqual([]);
  });

  it("words each failing pre-flight item as the failure, not the passing label", () => {
    const covered = pillWiring({ ...base, alerts: [{ id: "link_lost", level: "critical", title: "Link lost" }] });
    expect(covered.preflightFailing).toEqual([
      { id: "gps", label: "GPS fix below 3D" },
      { id: "home", label: "Home position not set" },
    ]);
  });

  it("lists no pre-flight items while the arm state is unknown (FC link down)", () => {
    expect(pillWiring({ ...base, armed: undefined }).preflightFailing).toEqual([]);
  });
});
