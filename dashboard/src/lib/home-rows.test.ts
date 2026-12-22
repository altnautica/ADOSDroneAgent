import { describe, expect, it } from "vitest";

import { fitRow, HOME_COLUMNS, homeRows, type HomeCardId } from "@/lib/home-rows";
import type { GroundRole, Profile } from "@ados/web-shared/api/types.ts";

const cards = (profile: Profile, role: GroundRole = "direct"): HomeCardId[] =>
  homeRows(profile, role).flatMap((r) => r.flatMap((c) => [...c.cards]));

describe("Home rows", () => {
  it.each([
    ["drone", "direct"],
    ["ground_station", "direct"],
    ["ground_station", "relay"],
    ["ground_station", "receiver"],
    ["visor", "direct"],
    ["workstation", "direct"],
    ["compute", "direct"],
    ["unknown", "direct"],
  ] as const)("fill twelve columns with no card twice on a %s (%s)", (profile, role) => {
    for (const row of homeRows(profile, role)) {
      expect(row.reduce((n, c) => n + c.span, 0)).toBe(HOME_COLUMNS);
    }
    const ids = cards(profile, role);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("give a missing card's room to its neighbours", () => {
    const cell = (id: HomeCardId | null, span: number) => ({ cards: id ? [id] : [], span });
    expect(fitRow([cell("fc", 4), cell(null, 4), cell("network", 4)]).map((c) => c.span)).toEqual([6, 6]);
    expect(fitRow([cell("fc", 7), cell(null, 5)]).map((c) => c.span)).toEqual([12]);
    expect(fitRow([cell("fc", 5), cell("network", 4), cell(null, 3)]).reduce((n, c) => n + c.span, 0)).toBe(12);
  });

  it("show flight-controller and radio cards only on the nodes that have them", () => {
    expect(cards("drone")).toEqual(expect.arrayContaining(["fc", "radioTx"]));
    for (const p of ["visor", "workstation", "compute"] as const) {
      expect(cards(p)).not.toEqual(expect.arrayContaining(["fc"]));
      expect(cards(p)).not.toEqual(expect.arrayContaining(["radioTx"]));
    }
    expect(cards("visor")).toEqual(expect.arrayContaining(["capture", "sensors"]));
    expect(cards("compute")).toEqual(expect.arrayContaining(["jobs", "computeNode", "services"]));
    expect(cards("compute")).not.toContain("video");
  });

  it("show mesh and sources by ground role", () => {
    expect(cards("ground_station", "direct")).not.toContain("mesh");
    expect(cards("ground_station", "relay")).toContain("mesh");
    expect(cards("ground_station", "relay")).not.toContain("sources");
    expect(cards("ground_station", "receiver")).toEqual(expect.arrayContaining(["mesh", "sources"]));
  });
});
