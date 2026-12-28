// Live detection feed for the on-box cockpit. Mints a scoped WebSocket ticket,
// opens a detections WebSocket of the agent that serves this page, decodes each
// `DetectionBatch`, and pushes it into the cockpit detections store so the
// overlay draws live boxes. The decode below maps the wire's snake_case contract
// field names onto the store's camelCase shape.
//
// Two sockets carry batches of the same shape:
//   - `/api/vision/detections/ws` on a node with its own vision engine;
//   - `/api/v1/ground-station/fleet/detections/ws` on a ground station, which
//     gathers every drone's batches, over Wi-Fi or the radio, and keeps their
//     detectors running while a client is connected.
//
// The ticket mint is unguarded on-box (it attaches an optional session/key only
// when reached off-box). A lost socket is dialled again at a fixed pace; until
// it is back the overlay ages the last boxes out rather than fabricating any.

import type {
  CockpitDetection,
  CockpitDetectionBatch,
  DetectionBox,
  LockState,
} from "@/stores/detections-store";
import { useDetectionsStore } from "@/stores/detections-store";
import { WS_TICKET_PROTOCOL } from "@ados/web-shared/ws-ticket.ts";
import { mintWsTicket } from "@ados/web-shared/ws-ticket-mint.ts";

/** The ticket scope of both sockets. */
export const VISION_DETECTIONS_SCOPE = "vision.detections";

/** The WebSocket of this node's own engine, and the one that carries every
 *  drone of a ground station. */
const OWN_ENGINE_PATH = "/api/vision/detections/ws";
const FLEET_PATH = "/api/v1/ground-station/fleet/detections/ws";

/** The engine normalizes frames to this default before inference, so a batch that
 *  omits explicit frame dimensions is scaled against these. Matches the agent's
 *  `vision.downscale_width` / `downscale_height` defaults. */
const DEFAULT_FRAME_WIDTH = 640;
const DEFAULT_FRAME_HEIGHT = 480;

/** The detection-batch wire version this cockpit speaks. The agent stamps `v` on
 *  every batch (`ados_protocol::framebus::VISION_DETECTION_VERSION`) and rejects a
 *  version it does not speak; the cockpit mirrors that contract. A batch whose `v`
 *  is present but does NOT equal this is DROPPED rather than mis-mapped onto a
 *  shape a newer version may have reshaped — never present garbage as data. A
 *  batch with no `v` (a transport that omits it) maps normally. */
const SUPPORTED_DETECTION_VERSION = 4;

const RECONNECT_MS = 3000;

/** One detection as it arrives on the wire (contract field names). The box and
 *  the richer percept fields are optional so a box-less percept, or a batch from
 *  an agent that predates a field, maps cleanly. */
interface WireDetection {
  bbox?: { x?: unknown; y?: unknown; width?: unknown; height?: unknown };
  class_label?: unknown;
  confidence?: unknown;
  track_id?: unknown;
  lock_state?: unknown;
}

/** A detection batch as the agent forwards it (contract field names). */
interface WireDetectionBatch {
  v?: unknown;
  model_id?: unknown;
  camera_id?: unknown;
  frame_id?: unknown;
  ts_ms?: unknown;
  frame_width?: unknown;
  frame_height?: unknown;
  detections?: unknown;
  crop_window?: unknown;
}

function num(v: unknown): number {
  return typeof v === "number" && Number.isFinite(v) ? v : 0;
}

function str(v: unknown): string {
  return typeof v === "string" ? v : "";
}

function lockState(v: unknown): LockState | null {
  return v === "locked" || v === "uncertain" || v === "lost" ? v : null;
}

/** A wire box with four finite numbers, else null. */
function wireBox(v: unknown): DetectionBox | null {
  if (!v || typeof v !== "object") return null;
  const b = v as Record<string, unknown>;
  const ok = (n: unknown) => typeof n === "number" && Number.isFinite(n);
  return ok(b.x) && ok(b.y) && ok(b.width) && ok(b.height)
    ? { x: b.x as number, y: b.y as number, width: b.width as number, height: b.height as number }
    : null;
}

function mapDetection(raw: WireDetection): CockpitDetection {
  const b = raw.bbox ?? {};
  const trackId =
    typeof raw.track_id === "number" && Number.isFinite(raw.track_id)
      ? raw.track_id
      : null;
  return {
    // Absent for a box-less percept (mask/pose/depth only); a box detector
    // always sends it.
    bbox:
      raw.bbox != null && typeof raw.bbox === "object"
        ? { x: num(b.x), y: num(b.y), width: num(b.width), height: num(b.height) }
        : undefined,
    classLabel: str(raw.class_label),
    confidence: num(raw.confidence),
    trackId,
    lockState: lockState(raw.lock_state),
  };
}

/**
 * Map a wire batch onto the store's camelCase shape (minus `receivedAt`, which
 * the store stamps). Returns `null` for a batch whose wire version is present but
 * NOT the one we speak: a newer version may reshape fields, so mapping it would
 * silently produce garbage. An absent `v` maps normally. Frame dimensions default
 * to the engine's normalized size unless the batch advertised them.
 */
export function mapWireBatch(
  raw: WireDetectionBatch,
): Omit<CockpitDetectionBatch, "receivedAt"> | null {
  if (raw.v !== undefined && raw.v !== SUPPORTED_DETECTION_VERSION) {
    return null;
  }
  const detections = Array.isArray(raw.detections)
    ? raw.detections.flatMap((d) =>
        d && typeof d === "object" ? [mapDetection(d as WireDetection)] : [],
      )
    : [];
  return {
    modelId: str(raw.model_id),
    cameraId: str(raw.camera_id),
    frameId: num(raw.frame_id),
    tsMs: num(raw.ts_ms),
    frameWidth: num(raw.frame_width) || DEFAULT_FRAME_WIDTH,
    frameHeight: num(raw.frame_height) || DEFAULT_FRAME_HEIGHT,
    detections,
    // Set only on a crop-only batch: its detections cover just this window.
    cropWindow: wireBox(raw.crop_window),
  };
}

/**
 * Parse a detection-batch JSON string (the contract's snake_case shape the WS
 * forwards) into the store's camelCase batch, or `null` when the text is
 * malformed / not an object / a version we do not speak. Malformed payloads are
 * dropped (returns null), never thrown.
 */
export function parseWireDetectionJson(
  text: string,
): Omit<CockpitDetectionBatch, "receivedAt"> | null {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return null;
  }
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  return mapWireBatch(raw as WireDetectionBatch);
}

/**
 * Parse one `{device_id, batch}` frame of the fleet socket into the store's
 * batch, or `null` when it is another drone's, malformed, or not a versioned
 * batch.
 */
export function parseFleetDetectionJson(
  text: string,
  deviceId: string,
): Omit<CockpitDetectionBatch, "receivedAt"> | null {
  let frame: { device_id?: unknown; batch?: WireDetectionBatch | null } | null;
  try {
    frame = JSON.parse(text);
  } catch {
    return null;
  }
  if (frame?.device_id !== deviceId || !frame.batch || frame.batch.v === undefined) return null;
  return mapWireBatch(frame.batch);
}

/**
 * Feed the store from this box's own vision engine. Returns a cleanup function
 * that closes the socket and clears the store so a stale box set does not
 * linger.
 */
export function connectVisionDetections(): () => void {
  return connectDetections(OWN_ENGINE_PATH, parseWireDetectionJson);
}

/**
 * Feed the store from one drone of this ground station's fleet, whichever link
 * carries it. Returns the same cleanup function.
 */
export function connectFleetDetections(deviceId: string): () => void {
  return connectDetections(FLEET_PATH, (text) => parseFleetDetectionJson(text, deviceId));
}

function connectDetections(
  path: string,
  parse: (text: string) => Omit<CockpitDetectionBatch, "receivedAt"> | null,
): () => void {
  if (typeof window === "undefined") return () => {};

  const setBatch = useDetectionsStore.getState().setBatch;
  const clearBatch = useDetectionsStore.getState().clear;

  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const url = `${proto}//${location.host}${path}`;

  let closed = false;
  let socket: WebSocket | null = null;
  let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
  const controller = new AbortController();

  const scheduleReconnect = () => {
    if (closed) return;
    clearTimeout(reconnectTimer);
    reconnectTimer = setTimeout(() => void connect(), RECONNECT_MS);
  };

  const connect = async () => {
    if (closed) return;
    const ticket = await mintWsTicket(VISION_DETECTIONS_SCOPE, controller.signal);
    if (closed) return;

    // The constructor throws SYNCHRONOUSLY when a subprotocol value is not a
    // valid token, and a throw here escapes before `onclose` is assigned, so
    // without this guard no reconnect would be scheduled and detections would
    // stay dead for the rest of the session. The physical button socket carries
    // the same guard.
    try {
      socket = ticket
        ? new WebSocket(url, [WS_TICKET_PROTOCOL, ticket])
        : new WebSocket(url);
    } catch {
      socket = null;
      scheduleReconnect();
      return;
    }

    socket.onmessage = (msg) => {
      const batch = parse(typeof msg.data === "string" ? msg.data : "");
      // A version this cockpit does not speak maps to null — skip it, never feed
      // the store a mis-mapped batch.
      if (batch) setBatch(batch);
    };

    socket.onclose = () => {
      socket = null;
      scheduleReconnect();
    };

    socket.onerror = () => {
      // onclose fires next and owns the reconnect.
      try {
        socket?.close();
      } catch {
        // already closing
      }
    };
  };

  void connect();

  return () => {
    closed = true;
    controller.abort();
    clearTimeout(reconnectTimer);
    if (socket) {
      socket.onclose = null;
      try {
        socket.close();
      } catch {
        // ignore
      }
      socket = null;
    }
    clearBatch();
  };
}
