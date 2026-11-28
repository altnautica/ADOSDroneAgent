// The on-box cockpit's live vision-detection state. The vision engine runs on
// this same companion, so the cockpit reads its OWN detections and paints boxes
// over the video — the on-edge differentiator a remote ground control cannot
// render cheaply. A single node's detections are kept here: the newest batch
// across every camera (the single-camera common case) plus the newest batch per
// camera id (so a multi-camera node can correlate boxes to the active leg and
// never paint one camera's boxes over another camera's video).
//
// A batch carries PIXEL-space boxes in the inference frame's own resolution
// (origin top-left); each batch declares that frame size so the overlay maps
// frame pixels onto the letterboxed video rectangle regardless of the panel's
// display size. The live WebSocket client (`@/lib/vision-detections-ws`) and the
// demo mock stream both feed this store through `setBatch`, so the overlay code
// path is identical whether the source is a real engine or the mock.

import { create } from "zustand";

import layersJson from "@ados/web-shared/cockpit-spec/layers.json";

/** A batch older than this draws at half alpha (`layers.json` `staleness`,
 *  the same clock every layer ages on). */
export const DETECTION_DIM_MS: number = layersJson.staleness.dim_after_ms;
/** Past this a batch's boxes are hidden, so a stopped feed does not pin the
 *  last frame's boxes on screen (`layers.json` `staleness`). */
export const DETECTION_STALE_MS: number = layersJson.staleness.hide_after_ms;
/** The alpha a dimmed batch draws at. */
export const DETECTION_DIM_ALPHA = 0.5;

/** How a batch draws at its age: full, dimmed or not at all. */
export type BatchStage = "fresh" | "dim" | "hidden";

/** The stage of a batch received at `receivedAt` (epoch ms), or of no batch. */
export function batchStage(receivedAt: number | null | undefined, nowMs: number): BatchStage {
  if (receivedAt == null) return "hidden";
  const age = nowMs - receivedAt;
  return age > DETECTION_STALE_MS ? "hidden" : age > DETECTION_DIM_MS ? "dim" : "fresh";
}

/** Whether the targets layer raises its "Targets unavailable" chip: a
 *  detector runs for the camera (a batch arrived, or the detection lease
 *  reports detecting) and its batch is hidden. Without a detector there is
 *  nothing to call unavailable. */
export function targetsUnavailable(stage: BatchStage, detector: boolean): boolean {
  return detector && stage === "hidden";
}

/** Discrete identity-lock state of a track this frame, mirroring the vision
 *  contract `LockState` (lowercase on the wire). `locked` = the tracker held the
 *  identity; `uncertain` = a weak/provisional association; `lost` = the track
 *  could not be re-associated. Carrying it lets the overlay show identity
 *  uncertainty honestly instead of hiding a silent swap. */
export type LockState = "locked" | "uncertain" | "lost";

/** A pixel-space bounding box (origin top-left) in the inference frame's own
 *  resolution. Mirrors the vision-contract `BoundingBox`. */
export interface DetectionBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** One percept the overlay can paint. The wire carries richer optional fields
 *  (mask, keypoints, depth, world position); the box overlay reads only the box
 *  plus the identity/confidence signal, so those extras are decoded-and-ignored
 *  rather than typed here. `bbox` is optional because a box-less percept (a
 *  mask/pose/depth-only reading) has no box to paint. */
export interface CockpitDetection {
  /** The 2D box in frame pixels. Absent for a box-less percept. */
  bbox?: DetectionBox;
  classLabel: string;
  confidence: number;
  /** Stable track id across frames (tracking models only). Absent for a
   *  stateless detector. */
  trackId?: number | null;
  /** Discrete identity-lock state this frame. Absent when the source reports
   *  none. */
  lockState?: LockState | null;
}

/** One frame's batch of detections, plus the frame size its boxes are expressed
 *  in and the epoch-ms receipt stamp used to age stale boxes out. */
export interface CockpitDetectionBatch {
  modelId: string;
  cameraId: string;
  frameId: number;
  tsMs: number;
  /** The inference frame resolution the boxes are expressed in. The overlay
   *  scales boxes by (renderedVideoRect / frame). */
  frameWidth: number;
  frameHeight: number;
  detections: CockpitDetection[];
  /** Set only on a crop-only batch: its detections cover just this window
   *  (frame pixels), and the overlay holds the camera's latest whole-frame
   *  boxes outside it (`holdOutsideCrop`). Absent from older agents. */
  cropWindow?: DetectionBox | null;
  /** Epoch ms this cockpit received the batch, stamped by `setBatch`. */
  receivedAt: number;
}

/** How long a whole-frame batch's boxes are held outside later crop windows,
 *  by capture time (`tsMs`). */
export const CROP_HOLD_MS = 1000;

/**
 * The detections to draw for `batch`, given the camera's latest whole-frame
 * batch `full`. A batch without `cropWindow` replaces everything. A crop-only
 * batch draws its own detections plus `full`'s boxes whose centre lies outside
 * the window, minus any whose track id the crop batch reports, while `full` is
 * no more than `CROP_HOLD_MS` older than `batch`.
 */
export function holdOutsideCrop(
  full: Omit<CockpitDetectionBatch, "receivedAt"> | null | undefined,
  batch: Omit<CockpitDetectionBatch, "receivedAt">,
): CockpitDetection[] {
  const win = batch.cropWindow;
  if (!win || !full || batch.tsMs - full.tsMs > CROP_HOLD_MS) return batch.detections;
  const seen = new Set(batch.detections.flatMap((d) => (d.trackId != null ? [d.trackId] : [])));
  const held = full.detections.filter((d) => {
    if (!d.bbox || (d.trackId != null && seen.has(d.trackId))) return false;
    const cx = d.bbox.x + d.bbox.width / 2;
    const cy = d.bbox.y + d.bbox.height / 2;
    return cx < win.x || cx > win.x + win.width || cy < win.y || cy > win.y + win.height;
  });
  return [...batch.detections, ...held];
}

interface DetectionsState {
  /** Newest batch across all cameras — the single-camera common case reads
   *  this directly. */
  latest: CockpitDetectionBatch | null;
  /** Newest batch per camera id, so a multi-camera node can pick the batch that
   *  belongs to the active video leg. */
  byCamera: Record<string, CockpitDetectionBatch>;
  /** Newest batch without a crop window per camera: the boxes a crop-only
   *  batch holds outside its window. */
  fullByCamera: Record<string, CockpitDetectionBatch>;
  /** Replace the latest batch (and its per-camera entry). `receivedAt` is
   *  stamped here so callers do not have to. */
  setBatch: (batch: Omit<CockpitDetectionBatch, "receivedAt">) => void;
  /** Drop all detections (on feed stop / cockpit leaving the flying view). */
  clear: () => void;
}

export const useDetectionsStore = create<DetectionsState>((set) => ({
  latest: null,
  byCamera: {},
  fullByCamera: {},
  setBatch: (batch) =>
    set((state) => {
      const stamped: CockpitDetectionBatch = {
        ...batch,
        detections: holdOutsideCrop(state.fullByCamera[batch.cameraId], batch),
        receivedAt: Date.now(),
      };
      return {
        latest: stamped,
        byCamera: { ...state.byCamera, [stamped.cameraId]: stamped },
        fullByCamera: batch.cropWindow
          ? state.fullByCamera
          : { ...state.fullByCamera, [stamped.cameraId]: stamped },
      };
    }),
  clear: () => set({ latest: null, byCamera: {}, fullByCamera: {} }),
}));
