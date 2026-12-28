import { beforeEach, describe, expect, it, vi } from "vitest";

import { parsePilotTarget, takePilotTarget, usePilotTargetStore } from "@/stores/pilot-target-store";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";

const answer = (over: Record<string, unknown>) => ({
  ground_station: true,
  device_id: "drone-0002",
  block: null,
  ...over,
});
const flown = () => usePilotTargetStore.getState().deviceId;

describe("the drone a cockpit flies", () => {
  beforeEach(() => usePilotTargetStore.setState({ groundStation: false, deviceId: null, block: null }));

  it("is the ground station's selection, and nobody on a drone", () => {
    expect(parsePilotTarget(answer({}))).toEqual({ groundStation: true, deviceId: "drone-0002", block: null });
    expect(parsePilotTarget(answer({ ground_station: false }))).toMatchObject({ deviceId: null, block: null });
    expect(parsePilotTarget({ detail: "Not found" })).toBeNull();
  });

  it("is nobody while blocked, and every reason reads as a sentence", () => {
    for (const block of ["no_fleet_table", "no_drone", "none_selected", "a_later_reason"]) {
      const t = parsePilotTarget(answer({ block, device_id: null }))!;
      expect(t.deviceId, block).toBeNull();
      expect(refusalText(t.block), block).not.toContain("_");
    }
    // An answer with neither a drone nor a reason is no permission to send.
    expect(parsePilotTarget(answer({ device_id: null }))!.block).toBe("target_unknown");
  });

  it("stays through a restart of the control service, and follows every real answer", () => {
    const none = (block: string) => answer({ block, device_id: null });
    takePilotTarget(none("no_fleet_table"));
    expect(flown()).toBeNull();
    takePilotTarget(answer({}));
    const seen = vi.fn();
    const stop = usePilotTargetStore.subscribe(seen);
    for (let i = 0; i < 100; i++) takePilotTarget(none("no_fleet_table"));
    expect(seen).not.toHaveBeenCalled();
    stop();
    takePilotTarget(answer({ device_id: "drone-0003" }));
    expect(flown()).toBe("drone-0003");
    takePilotTarget(none("none_selected"));
    expect(flown()).toBeNull();
    // A choice that ended does not come back from memory.
    takePilotTarget(none("no_fleet_table"));
    expect(flown()).toBeNull();
  });

  it("tells readers only about a change", () => {
    const seen = vi.fn();
    const stop = usePilotTargetStore.subscribe(seen);
    takePilotTarget(answer({}));
    takePilotTarget(answer({}));
    takePilotTarget(null);
    expect(seen).toHaveBeenCalledTimes(1);
    stop();
  });
});
