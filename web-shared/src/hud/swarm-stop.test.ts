// A slot reads stopped only on proof from that drone: the latch, plus either
// an accepted Pause or the ground under it.

import { describe, expect, it } from "vitest";

import { STOP_CONFIRM_MS, slotStopVerdict, type SlotStopInput, type SlotStopReading } from "./swarm-stop";

const reading = (over: Partial<SlotStopReading> = {}): SlotStopReading => ({
  latched: true,
  epoch: 8,
  airborne: true,
  ghost: false,
  ageMs: 200,
  ...over,
});
const verdict = (over: Partial<SlotStopInput> = {}) =>
  slotStopVerdict({
    epoch: 8,
    latch: { state: "none" },
    pause: { state: "ok" },
    reading: reading(),
    elapsedMs: STOP_CONFIRM_MS,
    ...over,
  });

describe("slotStopVerdict", () => {
  it.each<[string, Partial<SlotStopInput>]>([
    ["the beacon shows the latch and the pilot took Pause", {}],
    ["the drone's own agent took the stop, though nothing is heard", { latch: { state: "ok" }, reading: null }],
    ["it is latched on the ground, where there is nothing to pause", {
      pause: { state: "failed", reason: "not_armed" },
      reading: reading({ airborne: false }),
    }],
    ["a later stop latched it", { reading: reading({ epoch: 9 }) }],
  ])("confirms when %s", (_why, over) => {
    expect(verdict(over)).toEqual({ state: "confirmed", reason: null, detail: null });
  });

  it.each<[string, Partial<SlotStopInput>, string]>([
    ["the latch in the beacon is from an earlier stop", { reading: reading({ epoch: 7 }) }, "not_latched"],
    ["no node answered, so no epoch proves anything", { epoch: null }, "not_latched"],
    ["the drone went silent in the air", { reading: reading({ ghost: true, ageMs: 9000 }) }, "silent"],
    ["the last beacon is old", { reading: reading({ ageMs: 3000 }) }, "silent"],
    ["nothing was ever heard", { reading: null }, "silent"],
    ["someone resumed the swarm since", { latch: { state: "ok" }, reading: reading({ latched: false, epoch: 9 }) }, "resumed"],
    ["Pause was refused in the air", { pause: { state: "failed", reason: "failsafe" } }, "pause_failed"],
    ["Pause got no answer", { pause: { state: "sending" } }, "pause_no_answer"],
    ["no path carries a Pause to it", { pause: { state: "none" } }, "pause_not_sent"],
  ])("does not confirm when %s", (_why, over, reason) => {
    expect(verdict(over)).toMatchObject({ state: "not_confirmed", reason });
  });

  it("waits for proof only until the deadline, and a refusal ends the wait at once", () => {
    const early = { elapsedMs: STOP_CONFIRM_MS - 1 };
    expect(verdict({ ...early, reading: null }).state).toBe("waiting");
    expect(verdict({ ...early, pause: { state: "sending" } }).state).toBe("waiting");
    expect(verdict({ ...early, pause: { state: "failed", reason: "failsafe" } })).toEqual({
      state: "not_confirmed",
      reason: "pause_failed",
      detail: "failsafe",
    });
  });
});
