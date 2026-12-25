// The target menu's gates: a designating plugin action locks the target as it
// stands when sent, then turns the follow toggle skill on only through the
// skill's own confirm sheet (never directly); a pick during a follow asks
// before it changes the subject; Stop and Release always switch it off.

import { beforeEach, describe, expect, it, vi } from "vitest";

import type * as ExtensionsStore from "@/stores/extensions-store";

vi.mock("@/lib/api", () => ({
  designateTarget: vi.fn(),
  putPluginConfig: vi.fn(),
  sendCommand: vi.fn(),
}));
vi.mock("@/stores/extensions-store", async (orig) => ({
  ...(await orig<typeof ExtensionsStore>()),
  activateExtensionSkill: vi.fn(),
}));

import { designateTarget, putPluginConfig } from "@/lib/api";
import { parseExtensionDetail, type TargetAction } from "@/lib/extensions";
import type { SkillContext } from "@/lib/skills";
import { lockTarget, pickTarget, releaseTarget, runTargetAction, type CameraPick } from "@/lib/target-actions";
import { ApiError } from "@ados/web-shared/api-fetch.ts";
import { onToast, type ToastMessage } from "@ados/web-shared/api/toast.ts";
import { parseFollowState } from "@ados/web-shared/hud/nav-types.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { useConfirmStore } from "@/stores/confirm-store";
import { useDetectionsStore, type CockpitDetection } from "@/stores/detections-store";
import { activateExtensionSkill, useExtensionsStore } from "@/stores/extensions-store";
import { useNavStreamStore } from "@/stores/nav-stream-store";
import { useTargetChangeStore } from "@/stores/target-change-store";

const FOLLOW = "com.altnautica.follow-me";
const SKILL_ID = `${FOLLOW}:follow`;
const ext = parseExtensionDetail(FOLLOW, {
  manifest: {
    gcs: {
      contributes: {
        skills: [
          {
            id: "follow",
            label: "Follow",
            icon: "crosshair",
            category: "behavior",
            toggle: true,
            confirm: true,
            arm_requirement: "any",
            activation: { via: "config", config_key: "active" },
            state: { via: "event", topic: "follow.state" },
          },
        ],
        target_actions: [
          { id: "follow", label: "Follow", designate: true, config_key: "active", config_value: true },
          { id: "stop", label: "Stop", config_key: "active", config_value: false },
          { id: "tag", label: "Tag", config_key: "tag", config_value: "x" },
        ],
      },
    },
  },
});
const [followAction, stopAction, tagAction] = ext.targetActions as [TargetAction, TargetAction, TargetAction];
const bbox = { x: 1, y: 2, width: 3, height: 4 };
const target: CameraPick = { cameraId: "main", bbox, classLabel: "person", confidence: 0.9, trackId: 12, pickedAt: 0 };

/** The detector's newest batch on `main`. */
function see(...detections: CockpitDetection[]): void {
  useDetectionsStore.getState().setBatch({ modelId: "m", cameraId: "main", frameId: 1, tsMs: 1, frameWidth: 640, frameHeight: 360, detections });
}
const person = (trackId: number | null, box = bbox): CockpitDetection => ({ bbox: box, classLabel: "person", confidence: 0.9, trackId });

function setFollow(raw: Record<string, unknown>): void {
  useNavStreamStore.getState().ingest({ kind: "follow", data: parseFollowState(raw)! });
}

function ctx(active: boolean): SkillContext {
  return {
    fcConnected: true,
    live: true,
    armed: true,
    reported: { [SKILL_ID]: { state: active ? "active" : "idle" } },
  };
}

describe("target actions", () => {
  const toasts: ToastMessage[] = [];
  onToast((t) => toasts.push(t));

  beforeEach(() => {
    vi.mocked(designateTarget).mockReset().mockResolvedValue({ designated: true, track_id: 12 } as never);
    vi.mocked(putPluginConfig).mockReset().mockResolvedValue({});
    vi.mocked(activateExtensionSkill).mockReset().mockResolvedValue(undefined as never);
    useExtensionsStore.setState({ extensions: [ext] });
    useNavStreamStore.getState().clear();
    useConfirmStore.setState({ pending: null });
    useTargetChangeStore.setState({ confirm: null });
    useDetectionsStore.getState().clear();
    see(person(12));
    toasts.length = 0;
  });

  it("Follow locks the track, then opens the skill's confirm sheet instead of starting", async () => {
    await runTargetAction(followAction, target, ctx(false));
    expect(designateTarget).toHaveBeenCalledWith("main", bbox, expect.objectContaining({ trackId: 12 }));
    expect(useNavStreamStore.getState().designated).toEqual({ cameraId: "main", trackId: 12, bbox });
    expect(useConfirmStore.getState().pending?.skill.id).toBe(SKILL_ID);
    expect(activateExtensionSkill).not.toHaveBeenCalled();
  });

  it("sends the box the subject has now, not the one it was picked at", async () => {
    const walked = { x: 200, y: 20, width: 30, height: 60 };
    see(person(12, walked), person(9));
    await lockTarget(target);
    expect(designateTarget).toHaveBeenCalledWith("main", walked, expect.objectContaining({ trackId: 12 }));
  });

  it("asks for a new pick when the subject left, never locking who stands there now", async () => {
    see(person(9));
    expect(await lockTarget(target)).toBe(false);
    expect(designateTarget).not.toHaveBeenCalled();
    expect(toasts.map((t) => t.message)).toEqual([refusalText("track_gone")]);
  });

  it("words the engine's own refusals", async () => {
    vi.mocked(designateTarget).mockRejectedValue(new ApiError("HTTP 409", 409, { detail: "tracker_off" }));
    expect(await lockTarget(target)).toBe(false);
    expect(toasts.map((t) => t.message)).toEqual([refusalText("tracker_off")]);
  });

  it("a refused lock never reaches the confirm gate", async () => {
    vi.mocked(designateTarget).mockResolvedValue({ designated: false } as never);
    await runTargetAction(followAction, target, ctx(false));
    expect(useConfirmStore.getState().pending).toBeNull();
    expect(useNavStreamStore.getState().designated).toBeNull();
  });

  it("refuses to follow from a camera that is not calibrated, and still locks from it", async () => {
    await runTargetAction(followAction, target, ctx(false), false);
    expect(designateTarget).not.toHaveBeenCalled();
    expect(toasts.map((t) => t.description)).toEqual([refusalText("camera_uncalibrated")]);
    await pickTarget(target);
    expect(designateTarget).toHaveBeenCalledTimes(1);
  });

  it("Follow on an already-active skill opens nothing", async () => {
    await runTargetAction(followAction, target, ctx(true));
    expect(useConfirmStore.getState().pending).toBeNull();
  });

  it("asks before a pick takes a running follow to another subject", async () => {
    setFollow({ active: true, phase: "following", track_id: 7 });
    await pickTarget(target);
    expect(designateTarget).not.toHaveBeenCalled();
    await useTargetChangeStore.getState().answer(false);
    expect(designateTarget).not.toHaveBeenCalled();

    await pickTarget(target);
    await useTargetChangeStore.getState().answer(true);
    expect(designateTarget).toHaveBeenCalledTimes(1);
    expect(useTargetChangeStore.getState().confirm).toBeNull();
  });

  it("does not ask for the subject already followed, nor while the follow waits for a pick", async () => {
    setFollow({ active: true, phase: "following", track_id: 12 });
    await pickTarget(target);
    setFollow({ active: true, phase: "holding-await-operator", track_id: 7 });
    await pickTarget(target);
    expect(designateTarget).toHaveBeenCalledTimes(2);
  });

  it("Stop is a tap that is sent whatever this screen last heard", async () => {
    for (const active of [true, false]) {
      vi.mocked(activateExtensionSkill).mockClear();
      await runTargetAction(stopAction, target, ctx(active));
      expect(useConfirmStore.getState().pending).toBeNull();
      expect(activateExtensionSkill).toHaveBeenCalledWith(FOLLOW, "active", false);
    }
  });

  it("a non-skill action writes the plugin key directly", async () => {
    await runTargetAction(tagAction, target, ctx(false));
    expect(putPluginConfig).toHaveBeenCalledWith(FOLLOW, "tag", "x");
    expect(designateTarget).not.toHaveBeenCalled();
  });

  it("Release clears the designation and switches the follow off, with no report of it yet", async () => {
    await lockTarget(target);
    await releaseTarget();
    expect(useNavStreamStore.getState().designated).toBeNull();
    expect(activateExtensionSkill).toHaveBeenCalledTimes(1);
    expect(activateExtensionSkill).toHaveBeenCalledWith(FOLLOW, "active", false);
  });
});
