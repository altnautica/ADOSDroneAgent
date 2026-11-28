import { readFileSync } from "node:fs";
import path from "node:path";

import { afterEach, describe, expect, it, vi } from "vitest";

import { currentArFrame } from "@/hooks/use-pilot";
import { pilotFresh } from "@ados/web-shared/hud/pilot-fresh.ts";
import { layerFrames } from "@/lib/layer-frames";
import { nextWaypointEtaS } from "@ados/web-shared/hud/chip-inputs.ts";
import { parseArFrame } from "@ados/web-shared/hud/cockpit-frames.ts";

const FIXTURES = path.resolve(__dirname, "../../../crates/ados-control/tests/fixtures");
const ar = parseArFrame(JSON.parse(readFileSync(path.join(FIXTURES, "ar-frame.json"), "utf8")))!;

const currentEta = () => {
  const { arFrame, arAgeMs } = currentArFrame();
  return nextWaypointEtaS(arFrame, arAgeMs);
};

describe("chip ETA clock", () => {
  afterEach(() => vi.restoreAllMocks());

  it("ages the ar frame on the monotonic clock, whatever the wall clock does", () => {
    layerFrames.putAr(ar);
    // The ground station sets its wall clock an hour forward after the page loaded.
    vi.spyOn(Date, "now").mockReturnValue(Date.now() + 3_600_000);
    expect(currentEta()).toBe(42);
    // And backwards: a frame 3 s old on the monotonic clock still expires.
    vi.spyOn(Date, "now").mockReturnValue(Date.now() - 3_600_000);
    layerFrames.ar.seen = performance.now() - 3000;
    expect(currentEta()).toBeNull();
  });
});

describe("pilot freshness", () => {
  it("is live below the spec's stale_after_ms and stale from it", () => {
    expect(pilotFresh(10_000, 10_000 + 1999)).toBe(true);
    expect(pilotFresh(10_000, 10_000 + 2000)).toBe(false);
    expect(pilotFresh(null, 10_000)).toBe(false);
  });
});
