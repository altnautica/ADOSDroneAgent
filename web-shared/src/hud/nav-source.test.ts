// Nav-source chip: the shared test vectors N1–N6 of 13-hud-v2 §14 plus the
// remaining rows.

import { describe, expect, it } from "vitest";

import { gpsFixWord, navSourceTextEn, resolveNavSource, sourceValueKey, type NavSourceInput } from "./nav-source";
import navSourceCases from "./fixtures/nav-source-cases.json";
import { parseNavState, type NavState } from "./nav-types";

function nav(over: Partial<NavState>): NavState {
  return {
    mode: "external_nav",
    activeSet: null,
    extnavHealth: null,
    healthReason: null,
    odomRateHz: null,
    lastResetCounter: null,
    obstacleRateHz: null,
    minObstacleM: null,
    gpsFix: null,
    poseAgeMs: null,
    ...over,
  };
}

function run(over: Partial<NavSourceInput>) {
  const r = resolveNavSource({
    ekf: { flags: 0, ageMs: 100 },
    gps: null,
    nav: null,
    lastCommandedSet: null,
    params: null,
    ...over,
  });
  return { ...navSourceTextEn(r), tone: r.tone, set: r.activeSet };
}

describe("resolveNavSource", () => {
  it("N1 GPS", () => {
    expect(
      run({
        ekf: { flags: 2 + 16, ageMs: 100 },
        gps: { fixType: 3, satellites: 14, hdop: 0.9 },
        params: { EK3_SRC1_POSXY: 3 },
      }),
    ).toEqual({ label: "GPS 3D·14", word: "GOOD", tone: "good", set: 1 });
  });

  it("N2 external nav degraded", () => {
    expect(
      run({
        ekf: { flags: 2 + 8, ageMs: 100 },
        nav: nav({ activeSet: 1, extnavHealth: "degraded" }),
        params: { EK3_SRC1_POSXY: 6 },
      }),
    ).toMatchObject({ label: "EXT NAV", word: "DEGRADED", tone: "warn" });
  });

  it("N3 optical flow on set 2", () => {
    expect(
      run({
        ekf: { flags: 2, ageMs: 100 },
        nav: nav({ activeSet: 2 }),
        params: { EK3_SRC2_POSXY: 0, EK3_SRC2_VELXY: 5 },
      }),
    ).toEqual({ label: "FLOW", word: "HOLD OK", tone: "good", set: 2 });
  });

  it("N4 constant position → DR", () => {
    expect(run({ ekf: { flags: 128, ageMs: 100 } })).toMatchObject({ label: "DR", word: "DRIFT", tone: "crit" });
  });

  it("N5 params unknown, external nav healthy", () => {
    expect(
      run({ ekf: { flags: 2 + 8, ageMs: 100 }, nav: nav({ extnavHealth: "good" }) }),
    ).toMatchObject({ label: "EXT NAV", word: "GOOD", tone: "good" });
  });

  it("N6 stale EKF report", () => {
    expect(run({ ekf: { flags: 2 + 16, ageMs: 2500 } })).toMatchObject({ label: "NAV —", word: null, tone: "muted" });
    expect(run({ ekf: null })).toMatchObject({ label: "NAV —" });
  });

  it("holds the EKF report fresh below 2000 ms and stale from 2000 ms", () => {
    expect(run({ ekf: { flags: 2 + 16, ageMs: 1999 } }).label).not.toBe("NAV —");
    expect(run({ ekf: { flags: 2 + 16, ageMs: 2000 } })).toMatchObject({ label: "NAV —", word: null, tone: "muted" });
  });

  it("GPS quality rows", () => {
    const base = { ekf: { flags: 2 + 16, ageMs: 0 }, params: { EK3_SRC1_POSXY: 3 } };
    expect(run({ ...base, gps: { fixType: 2, satellites: 5 } })).toMatchObject({ word: "NO FIX", tone: "crit" });
    expect(run({ ...base, ekf: { flags: 2 + 16 + 1024, ageMs: 0 }, gps: { fixType: 3, hdop: 0.8 } })).toMatchObject({
      word: "GLITCH",
      tone: "warn",
    });
    expect(run({ ...base, gps: { fixType: 6, satellites: 20, hdop: 2 } })).toMatchObject({
      label: "GPS RTK FIX·20",
      word: "FAIR",
    });
    expect(run({ ...base, gps: { fixType: 3, hdop: 3 } })).toMatchObject({ label: "GPS 3D", word: "POOR" });
  });

  it("external nav without a health report falls back to the flags", () => {
    const params = { EK3_SRC1_POSXY: 6 };
    expect(run({ ekf: { flags: 2 + 8, ageMs: 0 }, params })).toMatchObject({ word: "GOOD" });
    expect(run({ ekf: { flags: 2, ageMs: 0 }, params })).toMatchObject({ word: "NO FIX", tone: "crit" });
    expect(run({ ekf: { flags: 2 + 8, ageMs: 0 }, params, nav: nav({ extnavHealth: "lost" }) })).toMatchObject({
      word: "LOST",
      tone: "crit",
    });
  });

  it("uses the last commanded set when Navigation is absent", () => {
    const r = run({
      ekf: { flags: 2, ageMs: 0 },
      lastCommandedSet: 2,
      params: { EK3_SRC1_POSXY: 3, EK3_SRC2_POSXY: 0, EK3_SRC2_VELXY: 5 },
    });
    expect(r).toMatchObject({ label: "FLOW", set: 2 });
  });

  it("Navigation reporting no health on an external-nav set reads lost", () => {
    const ekf = { flags: 2 + 8, ageMs: 0 };
    const params = { EK3_SRC1_POSXY: 6 };
    const lost = { label: "EXT NAV", word: "LOST", tone: "crit" };
    expect(run({ ekf, params, nav: nav({ activeSet: 1 }) })).toMatchObject(lost);
    // Disengaged in flight, the EKF left on the set; and with the parameters unread.
    expect(run({ ekf, params, nav: nav({ mode: "off" }) })).toMatchObject(lost);
    expect(run({ ekf, nav: nav({}) })).toMatchObject(lost);
  });

  it("only the reasons the pilot stops on turn a degraded pose crit", () => {
    const row = (healthReason: string, extnavHealth: "degraded" | "lost" = "degraded") =>
      run({
        ekf: { flags: 2 + 8, ageMs: 0 },
        params: { EK3_SRC1_POSXY: 6 },
        nav: nav({ extnavHealth, healthReason }),
      });
    for (const r of ["corridor_flow", "corridor_flow_unjudged", "map_warmup", "scan_unmatched", "pose_sigma_wide"]) {
      expect(row(r), r).toMatchObject({ word: "DEGRADED", tone: "warn" });
      expect(row(r, "lost"), r).toMatchObject({ word: "LOST", tone: "crit" });
    }
    expect(row("corridor_unmeasured")).toMatchObject({ word: "CORRIDOR", tone: "crit" });
    for (const r of ["heading_unconfirmed", "imu_feed_stalled"]) {
      expect(row(r), r).toMatchObject({ word: "UNVERIFIED", tone: "crit" });
    }
  });

  it("derived rows when params are unknown", () => {
    expect(run({ ekf: { flags: 2 + 16, ageMs: 0 }, gps: { fixType: 3, satellites: 9, hdop: 1 } })).toMatchObject({
      label: "GPS 3D·9",
    });
    expect(run({ ekf: { flags: 2, ageMs: 0 } })).toMatchObject({ label: "FLOW", word: "HOLD OK" });
  });

  it("helpers", () => {
    expect(gpsFixWord(5)).toBe("rtkFloat");
    expect(gpsFixWord(0)).toBe("none");
    expect(sourceValueKey(6)).toBe("6");
    expect(sourceValueKey(undefined)).toBe("unknown");
  });
});

// The shared cases every port of the chip (TUI, Android) is tested against.
describe("nav-source golden cases (fixtures/nav-source-cases.json)", () => {
  type Case = {
    name: string;
    input: {
      ekf_flags: number;
      ekf_age_ms?: number;
      params?: Record<string, number>;
      gps?: { fix_type: number; satellites?: number; hdop?: number };
      nav?: Record<string, unknown>;
      position_unverified?: { reason: string; detail?: string };
    };
    expected: { label: string; word: string | null; tone: string };
  };
  for (const c of navSourceCases as Case[]) {
    it(c.name, () => {
      const i = c.input;
      const r = resolveNavSource({
        ekf: { flags: i.ekf_flags, ageMs: i.ekf_age_ms ?? 100 },
        gps: i.gps ? { fixType: i.gps.fix_type, satellites: i.gps.satellites, hdop: i.gps.hdop } : null,
        nav: i.nav ? parseNavState(i.nav) : null,
        lastCommandedSet: null,
        params: i.params ?? null,
        positionUnverified: i.position_unverified
          ? { reason: i.position_unverified.reason, detail: i.position_unverified.detail ?? null }
          : null,
      });
      expect({ ...navSourceTextEn(r), tone: r.tone }).toEqual(c.expected);
    });
  }
});
