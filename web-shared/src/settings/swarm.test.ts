import { describe, expect, it } from "vitest";

import { stepLeafChange } from "./guarded-leaf";
import { FORMATIONS, FORMATION_LABEL, SWARM_MODES, swarmModeLocked, toFormation } from "./swarm";

describe("swarm formations", () => {
  it("offers exactly the built-in generators, each labelled", () => {
    expect(FORMATIONS).toEqual(["line", "column", "wedge", "grid", "circle"]);
    for (const f of FORMATIONS) expect(FORMATION_LABEL[f].labelKey).toMatch(/^settingsMore\.swarm\./);
  });

  it("never reads an unknown formation as a valid one", () => {
    expect(toFormation("wedge")).toBe("wedge");
    expect(toFormation("diamond")).toBeNull();
    expect(toFormation(undefined)).toBeNull();
  });

  it("locks the modes that move the aircraft until experimental motion is on", () => {
    const locked = (flag: boolean | undefined) => SWARM_MODES.filter((m) => swarmModeLocked(m, flag));
    expect(locked(undefined)).toEqual(["flocking", "formation"]);
    expect(locked(false)).toEqual(["flocking", "formation"]);
    expect(locked(true)).toEqual([]);
  });

  it("writes without a guard", () => {
    expect(stepLeafChange({ key: "swarm.enabled", value: true }, false).kind).toBe("write");
  });
});
