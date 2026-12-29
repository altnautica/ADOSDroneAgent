import { describe, expect, it } from "vitest";

import { fcSetupUrls } from "./client";
import { revertText } from "./overview";
import { liveRows, needsFullStatus, outputQuestion, parseAction, parseFrame, parseStatus, parseStep, setupNeeded } from "./parse";
import { formatValue, paramNote } from "./strings";

const accel = {
  wizard: "ground",
  step: "accel",
  title_key: "setup.step.accel.title",
  body_key: "setup.step.accel.body",
  args: { pose: "level", inputs: { cells: { kind: "number", label_key: "setup.input.cells", value: 4, min: 1, max: 14 } } },
  image: "accel_level",
  state: "waiting_user",
  progress: 1.4,
  live: { pose: "level", poses_done: 0 },
  actions: [
    { id: "next_pose", label_key: "setup.action.next_pose", style: "primary", confirm: "none" },
    { id: "bad", label_key: "x", style: "loud", confirm: "none" },
  ],
  blockers: ["setup.blocker.armed", 3],
  result: null,
};

describe("setup step parser ", () => {
  it("asks about a motor by its number on the picture, not its place in the test order", () => {
    // Quad X: the second motor tested is motor 4.
    const live = { output_kind: "motor", output_index: 2, motor_number: 4, question_key: "setup.question.motor_position" };
    const index = (l: Record<string, unknown>) => outputQuestion(parseStep({ ...accel, step: "outputs", live: l })!)?.index;
    expect(index(live)).toBe(4);
    expect(liveRows(parseStep({ ...accel, step: "outputs", live })!)).toEqual([]);
    // Before the question the motor under test is still named.
    expect(liveRows(parseStep({ ...accel, step: "outputs", live: { ...live, question_key: undefined } })!)).toEqual([["motor_number", 4]]);
    expect(index({ ...live, motor_number: undefined })).toBe(2);
    expect(index({ ...live, output_kind: "surface", output_index: 3 })).toBe(3);
  });

  it("parses a step, clamps progress, drops malformed actions and blockers", () => {
    const s = parseStep(accel);
    expect(s).not.toBeNull();
    expect(s!.state).toBe("waiting_user");
    expect(s!.progress).toBe(1);
    expect(s!.actions.map((a) => a.id)).toEqual(["next_pose"]);
    expect(s!.blockers).toEqual(["setup.blocker.armed"]);
    expect(s!.inputs[0]).toMatchObject({ name: "cells", kind: "number", value: 4, min: 1, max: 14 });
    expect(s!.args.inputs).toBeUndefined();
  });

  it("accepts every step state and rejects unknown ones", () => {
    for (const state of ["pending", "running", "waiting_user", "done", "failed", "skipped"]) {
      expect(parseStep({ ...accel, state })?.state).toBe(state);
    }
    expect(parseStep({ ...accel, state: "paused" })).toBeNull();
    expect(parseStep({ ...accel, step: undefined })).toBeNull();
    expect(parseStep(null)).toBeNull();
  });

  it("parses the three confirm kinds", () => {
    for (const confirm of ["none", "hold", "hold_props_off"]) {
      expect(parseAction({ id: "a", label_key: "k", style: "danger", confirm })?.confirm).toBe(confirm);
    }
    expect(parseAction({ id: "a", label_key: "k", style: "danger", confirm: "maybe" })).toBeNull();
  });

  it("parses stream frames and ignores unknown kinds", () => {
    expect(parseFrame({ kind: "step", ts_ms: 1, data: accel })).not.toBeNull();
    expect(parseFrame({ kind: "bogus", ts_ms: 1, data: {} })).toBeNull();
  });

  it("reports setup needed only with a status in hand", () => {
    expect(setupNeeded(null)).toBe(false);
  });

  it("asks for a full status read while the FC's identity is missing", () => {
    const base = { uid: "fc", firmware: "ardupilot", firmware_version: null, vehicle_class: null, running: null, wizards: [], report: null, revert: null };
    expect(needsFullStatus(null)).toBe(true);
    // Read while the agent was restarting: no uid, or no firmware yet.
    expect(needsFullStatus({ ...base, uid: null })).toBe(true);
    expect(needsFullStatus({ ...base, firmware: null })).toBe(true);
    expect(needsFullStatus(base)).toBe(false);
  });

  it("follows a restore to its end, re-reading the status only while it runs", () => {
    const at = (state: string, failed: string[] = []) =>
      parseStatus({ uid: "fc", firmware: "ardupilot", wizards: [], revert: { snapshot: "a.param", state, failed } })!;
    for (const state of ["writing", "restarting"]) expect(needsFullStatus(at(state))).toBe(true);
    expect(needsFullStatus(at("done"))).toBe(false);
    expect(revertText(at("failed", ["INS_GYRO_FILTER"]).revert!)).toContain("INS_GYRO_FILTER");
    expect(revertText(at("failed").revert!)).not.toContain("{");
    expect(at("bogus").revert).toBeNull();
  });

  it("lifts the profile's parameter rows out of args and words the backstop rows", () => {
    const params = [{ name: "AVOID_ENABLE", value: 2, have: 0 }, { name: "AVOID_MARGIN", value: 1.3, have: "x" }, { name: "bad" }, { value: 1 }];
    const s = parseStep({ ...accel, step: "ados_profile", args: { params, reboots: true } })!;
    // `have` is the FC's current value; anything but a number reads as unknown.
    expect(s.params).toEqual([{ name: "AVOID_ENABLE", value: 2, have: 0 }, { name: "AVOID_MARGIN", value: 1.3, have: null }]);
    expect(s.args.reboots).toBe(true);
    expect(s.args.params).toBeUndefined();
    expect(parseStep(accel)!.params).toEqual([]);
    for (const name of ["AVOID_ENABLE", "AVOID_MARGIN", "AVOID_BEHAVE", "PRX1_TYPE", "OA_TYPE"]) expect(paramNote("ados_profile", name)).toBeTruthy();
    expect(paramNote("ados_profile", "GUID_TIMEOUT")).toBeNull();
    expect(formatValue([{ name: "AVOID_ENABLE", value: 2 }, { name: "AVOID_MARGIN", value: 1.3 }])).toBe("AVOID_ENABLE = 2, AVOID_MARGIN = 1.3");
  });
});

describe("fc-setup URLs", () => {
  it("builds every route and escapes segments", () => {
    expect(fcSetupUrls.status()).toBe("/api/v1/fc-setup");
    expect(fcSetupUrls.start("ground")).toBe("/api/v1/fc-setup/ground/start");
    expect(fcSetupUrls.action("ground", "outputs", "answer_yes")).toBe("/api/v1/fc-setup/ground/steps/outputs/actions/answer_yes");
    expect(fcSetupUrls.run("air", "autotune")).toBe("/api/v1/fc-setup/air/steps/autotune/run");
    expect(fcSetupUrls.abort("air")).toBe("/api/v1/fc-setup/air/abort");
    expect(fcSetupUrls.action("a b", "c/d", "e")).toBe("/api/v1/fc-setup/a%20b/steps/c%2Fd/actions/e");
    expect(fcSetupUrls.stream({ protocol: "https:", host: "drone.local" })).toBe("wss://drone.local/api/v1/fc-setup/stream");
  });
});
