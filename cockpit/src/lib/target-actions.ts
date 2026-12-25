// Running what the operator picks on a target: Lock (designate it on the
// agent), Release (drop the host designation and switch the follow off), and
// manifest-declared plugin target actions (designate, then write the plugin
// key). A plugin action that turns a toggle skill on goes through that skill's
// own gate and confirm tier (`requestSkill`), exactly like a skill picker tap;
// turning one off is a tap, because stopping makes the vehicle hold, and is
// always sent: what this screen last heard of the follow never decides it.
//
// A pick is sent as the target stands when it is sent (`currentPick`), not as
// it stood when the menu opened. One that would take a running follow to
// another subject waits for "Change target?" first.

import { designateTarget, putPluginConfig } from "@/lib/api";
import type { TargetAction } from "@/lib/extensions";
import { requestSkill, stopSkill } from "@/lib/skill-runner";
import { resolveSkillState, type Skill, type SkillContext } from "@/lib/skills";
import { ApiError, errorDetail } from "@ados/web-shared/api-fetch.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { hasSpecText } from "@ados/web-shared/hud/spec-text.ts";
import { changesFollowed, currentPick, type TargetPick } from "@ados/web-shared/hud/target-pick.ts";
import { DETECTION_STALE_MS, useDetectionsStore } from "@/stores/detections-store";
import { useExtensionsStore } from "@/stores/extensions-store";
import { ageOf, useNavStreamStore } from "@/stores/nav-stream-store";
import { useTargetChangeStore } from "@/stores/target-change-store";

const NOT_LOCKED = "Target not locked";

/** A picked target on one camera and when it was picked (epoch ms). */
export interface CameraPick extends TargetPick {
  cameraId: string;
  pickedAt: number;
}

/** The toggle skill a plugin drives through `configKey`, if any. */
export function skillForConfigKey(pluginId: string, configKey: string | null): Skill | null {
  if (!configKey) return null;
  for (const ext of useExtensionsStore.getState().extensions) {
    if (ext.pluginId !== pluginId) continue;
    const skill = ext.skills.find((s) => s.extension?.configKey === configKey);
    if (skill) return skill;
  }
  return null;
}

/** Designate the picked target as it stands now and mirror it in the host
 *  store. Returns false (with an error toast) when it moved out of reach or
 *  the agent refused. */
export async function lockTarget(pick: CameraPick): Promise<boolean> {
  const now = Date.now();
  const batch = useDetectionsStore.getState().byCamera[pick.cameraId];
  const fresh = batch && now - batch.receivedAt <= DETECTION_STALE_MS ? batch.detections : null;
  const target = currentPick(pick, now - pick.pickedAt, fresh);
  if (!target) {
    toast.err(refusalText("track_gone"));
    return false;
  }
  try {
    const res = await designateTarget(pick.cameraId, target.bbox, target);
    if (!res.designated) {
      toast.err(NOT_LOCKED, "The vision engine did not accept the box.");
      return false;
    }
    useNavStreamStore.getState().designate({
      cameraId: pick.cameraId,
      trackId: res.track_id ?? target.trackId,
      bbox: target.bbox,
    });
    return true;
  } catch (e) {
    const code = e instanceof ApiError ? (e.code ?? errorDetail(e.body, "")) : "";
    if (code && hasSpecText(`refusal.${code}`)) toast.err(refusalText(code));
    else toastFromError(e, NOT_LOCKED);
    return false;
  }
}

/** Run `send` now, or once the operator agrees to change target when the pick
 *  would take a running follow to another subject. */
async function askBeforeChange(trackId: number | null, send: () => Promise<unknown>): Promise<void> {
  const { follow } = useNavStreamStore.getState();
  if (changesFollowed(follow?.data ?? null, ageOf(follow, Date.now()), trackId)) useTargetChangeStore.getState().ask(send);
  else await send();
}

/** Lock a picked target, asking first during a follow. */
export function pickTarget(pick: CameraPick): Promise<void> {
  return askBeforeChange(pick.trackId, () => lockTarget(pick));
}

/** Release the target: clear the host designation and switch every
 *  follow-type toggle skill off (a tap, never a held confirm). */
export async function releaseTarget(): Promise<void> {
  useNavStreamStore.getState().designate(null);
  const follows = new Set<Skill>();
  for (const ext of useExtensionsStore.getState().extensions) {
    for (const action of ext.targetActions) {
      const skill = action.designate ? skillForConfigKey(action.pluginId, action.configKey) : null;
      if (skill?.extension?.toggle) follows.add(skill);
    }
  }
  await Promise.all([...follows].map(stopSkill));
}

/** Run a plugin target action on a picked target. `calibrated` is whether the
 *  camera's geometry is set (null when unknown): without it the drone has no
 *  range to anyone in the picture, so nothing that flies on one starts. */
export async function runTargetAction(
  action: TargetAction,
  target: CameraPick,
  ctx: SkillContext,
  calibrated: boolean | null = null,
): Promise<void> {
  if (!action.designate) {
    await writeAction(action, ctx);
    return;
  }
  if (action.configKey && action.configValue === true && calibrated === false) {
    toast.err(action.label, refusalText("camera_uncalibrated"));
    return;
  }
  await askBeforeChange(target.trackId, async () => {
    if (await lockTarget(target)) await writeAction(action, ctx);
  });
}

/** Write a plugin target action's key, through its toggle skill if it has one. */
async function writeAction(action: TargetAction, ctx: SkillContext): Promise<void> {
  if (!action.configKey) return;
  const skill = skillForConfigKey(action.pluginId, action.configKey);
  if (skill?.extension?.toggle) {
    if (action.configValue !== true) await stopSkill(skill);
    else if (!resolveSkillState(skill, ctx).active) requestSkill(skill, ctx);
    return;
  }
  try {
    await putPluginConfig(action.pluginId, action.configKey, action.configValue);
  } catch (e) {
    toastFromError(e, `${action.label} failed`);
  }
}
