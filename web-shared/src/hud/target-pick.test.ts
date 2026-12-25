import { describe, expect, it } from "vitest";

import { FOLLOW_MODE_FORGET_MS } from "./follow-chrome";
import { followHoldText, followStoppedText } from "./follow-words";
import { parseFollowState } from "./nav-types";
import {
  PICK_BOX_MAX_AGE_MS,
  changesFollowed,
  currentPick,
  followedTrack,
  pickFromBox,
  type PickSource,
  type TargetPick,
} from "./target-pick";

const box = (x: number) => ({ x, y: 100, width: 40, height: 80 });
const person = (trackId: number | null, x: number): PickSource => ({ bbox: box(x), classLabel: "person", confidence: 0.9, trackId });
const pick = (trackId: number | null, x: number): TargetPick => ({ trackId, bbox: box(x), classLabel: "person", confidence: 0.9 });
const follow = (raw: Record<string, unknown>) => parseFollowState({ active: true, ...raw })!;

describe("currentPick", () => {
  it("follows a tracked pick to where it stands now", () => {
    expect(currentPick(pick(12, 100), 5000, [person(12, 300)])).toEqual(pick(12, 300));
  });

  it("refuses a track that left, whoever stands on its box and however fresh the pick", () => {
    expect(currentPick(pick(12, 100), 0, [person(9, 100)])).toBeNull();
    expect(currentPick(pick(12, 100), 0, null)).toBeNull();
  });

  it("sends a young untracked box as picked, an old one only where something of its class still is", () => {
    const p = pick(null, 100);
    expect(currentPick(p, PICK_BOX_MAX_AGE_MS, null)).toBe(p);
    const old = PICK_BOX_MAX_AGE_MS + 1;
    expect(currentPick(p, old, [person(7, 110)])).toEqual(pick(7, 110));
    expect(currentPick(p, old, [person(7, 180)])).toBeNull();
    expect(currentPick(p, old, [{ ...person(7, 100), classLabel: "car" }])).toBeNull();
    expect(currentPick(p, old, null)).toBeNull();
  });
});

describe("pickFromBox", () => {
  it("takes the detection a drag was drawn round, else the dragged box", () => {
    expect(pickFromBox(box(105), [person(3, 60), person(12, 100)])).toEqual(pick(12, 100));
    expect(pickFromBox(box(500), [person(12, 100)])).toEqual({ trackId: null, bbox: box(500), classLabel: "", confidence: 0 });
  });
});

describe("followedTrack", () => {
  it("reads the track and camera from the follow, with a fallback camera", () => {
    expect(followedTrack(follow({ phase: "following", track_id: 5, target_bbox: { camera_id: "belly" } }), "main")).toEqual({ cameraId: "belly", trackId: 5 });
    expect(followedTrack(follow({ phase: "holding", track_id: 5 }), "main")).toEqual({ cameraId: "main", trackId: 5 });
    expect(followedTrack(follow({ phase: "holding", track_id: 5 }), null)).toBeNull();
  });

  it("is null while idle, with no track, or with no report", () => {
    expect(followedTrack(follow({ phase: "idle", track_id: 5 }), "main")).toBeNull();
    expect(followedTrack(follow({ phase: "holding" }), "main")).toBeNull();
    expect(followedTrack(null, "main")).toBeNull();
  });
});

describe("changesFollowed", () => {
  const following = follow({ phase: "following", track_id: 5 });

  it("is true for any other subject while the follow runs, even once its report went stale", () => {
    expect(changesFollowed(following, 0, 6)).toBe(true);
    expect(changesFollowed(following, 0, null)).toBe(true);
    expect(changesFollowed(following, FOLLOW_MODE_FORGET_MS, 6)).toBe(true);
  });

  it("is false for the same subject, a forgotten or idle follow, and one waiting for a pick", () => {
    expect(changesFollowed(following, 0, 5)).toBe(false);
    expect(changesFollowed(following, FOLLOW_MODE_FORGET_MS + 1, 6)).toBe(false);
    expect(changesFollowed(follow({ phase: "idle" }), 0, 6)).toBe(false);
    expect(changesFollowed(follow({ phase: "holding-await-operator", track_id: 5 }), 0, 6)).toBe(false);
    expect(changesFollowed(null, 0, 6)).toBe(false);
  });
});

describe("the follow's reasons in words", () => {
  it("reads a refusal as the pilot's own reason", () => {
    expect(followHoldText(follow({ phase: "holding", hold_reason: "lease-refused", refusal: "no_obstacle_data" }))).toMatch(/^No obstacle sensor data/);
    expect(followHoldText(follow({ phase: "holding", hold_reason: "lease-refused" }))).toBe("The pilot cannot hand over the vehicle");
    expect(followHoldText(follow({ phase: "holding", hold_reason: "camera-uncalibrated" }))).toBe("Camera not calibrated");
    expect(followHoldText(follow({ phase: "following", hold_reason: "lease-refused" }))).toBeNull();
  });

  it("names why the follow stopped: a revoke reason, a refusal code, or the code itself", () => {
    expect(followStoppedText("goal-timeout")).toBe("Follow stopped: The follow stopped steering");
    expect(followStoppedText("operator_hold")).toBe("Follow stopped: The operator took control");
    expect(followStoppedText("no_obstacle_data")).toMatch(/^Follow stopped: No obstacle sensor data/);
    expect(followStoppedText("something-new")).toContain("something-new");
  });
});
