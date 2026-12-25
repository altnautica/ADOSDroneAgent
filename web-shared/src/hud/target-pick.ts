/**
 * @module hud/target-pick
 * @description Which target a pick means when it is acted on. A pick is made
 * on one detection batch and sent after a menu, a confirm hold or a prompt,
 * and the subject may have walked on meanwhile: a tracked pick is looked up by
 * its track id in the newest batch, an untracked one by overlap, and a pick
 * that cannot be found is refused rather than sent at its old box. Also which
 * track the follow itself reports, and whether a new pick would take the drone
 * off the subject it follows now. Pure.
 *
 * @license GPL-3.0-only
 */

import { FOLLOW_MODE_FORGET_MS } from "./follow-chrome";
import type { FollowState } from "./nav-types";

/** A pixel-space box (origin top-left) in the inference frame. */
export interface PickBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** What a detection gives a pick. */
export interface PickSource {
  bbox?: PickBox | null;
  classLabel: string;
  confidence: number;
  trackId?: number | null;
}

/** A picked target. */
export interface TargetPick {
  trackId: number | null;
  bbox: PickBox;
  classLabel: string;
  confidence: number;
}

/** An untracked box is sent as picked while it is this young. */
export const PICK_BOX_MAX_AGE_MS = 1500;
/** The overlap that makes two boxes the same object. */
export const PICK_MIN_IOU = 0.3;

/** Intersection over union of two boxes, 0 when they do not touch. */
export function boxIou(a: PickBox, b: PickBox): number {
  const w = Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x);
  const h = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y);
  if (w <= 0 || h <= 0) return 0;
  const inter = w * h;
  return inter / (a.width * a.height + b.width * b.height - inter);
}

/** `d` as a pick, or null without a box. */
function pickOf(d: PickSource): TargetPick | null {
  return d.bbox ? { trackId: d.trackId ?? null, bbox: d.bbox, classLabel: d.classLabel, confidence: d.confidence } : null;
}

/** The detection that overlaps `box` most, at least {@link PICK_MIN_IOU}. */
function bestOverlap(box: PickBox, detections: readonly PickSource[], classLabel: string): TargetPick | null {
  let best: TargetPick | null = null;
  let bestIou = PICK_MIN_IOU;
  for (const d of detections) {
    const p = pickOf(d);
    if (!p || (classLabel !== "" && p.classLabel !== classLabel)) continue;
    const iou = boxIou(box, p.bbox);
    if (iou >= bestIou) {
      best = p;
      bestIou = iou;
    }
  }
  return best;
}

/**
 * The pick as it stands now, or null when the target moved and must be picked
 * again. `detections` is the camera's newest fresh batch, null when the feed
 * is stale. A tracked pick is only ever its own track. An untracked one goes
 * out as picked while young, then as whatever still overlaps it.
 */
export function currentPick(
  pick: TargetPick,
  ageMs: number,
  detections: readonly PickSource[] | null,
): TargetPick | null {
  if (pick.trackId !== null) {
    const live = detections?.find((d) => d.trackId === pick.trackId);
    return live ? pickOf(live) : null;
  }
  if (ageMs <= PICK_BOX_MAX_AGE_MS) return pick;
  return detections ? bestOverlap(pick.bbox, detections, pick.classLabel) : null;
}

/** A dragged box as a pick: the detection it was drawn round, else the box. */
export function pickFromBox(box: PickBox, detections: readonly PickSource[]): TargetPick {
  return bestOverlap(box, detections, "") ?? { trackId: null, bbox: box, classLabel: "", confidence: 0 };
}

/** One camera's track. */
export interface FollowedTrack {
  cameraId: string;
  trackId: number;
}

/**
 * The track a fresh `follow.state` reports as its subject, or null while idle
 * or with no track. `fallbackCameraId` stands in when the state names no
 * camera (the subject is out of frame).
 */
export function followedTrack(fresh: FollowState | null, fallbackCameraId: string | null): FollowedTrack | null {
  if (!fresh || fresh.phase === "idle" || fresh.trackId === null) return null;
  const cameraId = fresh.targetCameraId ?? fresh.predictedBbox?.cameraId ?? fallbackCameraId;
  return cameraId === null ? null : { cameraId, trackId: fresh.trackId };
}

/**
 * Whether picking `trackId` would move a running follow to another subject, so
 * the operator is asked first. Not while the follow waits for the operator
 * (it asked for a pick), nor for the subject it already follows. A report that
 * stopped arriving still counts as a running follow until it is forgotten.
 */
export function changesFollowed(follow: FollowState | null, ageMs: number, trackId: number | null): boolean {
  if (!follow || ageMs > FOLLOW_MODE_FORGET_MS) return false;
  if (follow.phase === "idle" || follow.phase === "holding-await-operator") return false;
  return trackId === null || trackId !== follow.trackId;
}
