import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@ados/web-shared/ws-ticket-mint.ts", () => ({ mintWsTicket: vi.fn(async () => "ticket") }));

import { connectFleetDetections } from "@/lib/vision-detections-ws";
import { useDetectionsStore } from "@/stores/detections-store";

const sockets: FakeSocket[] = [];
class FakeSocket {
  onmessage: ((m: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  closed = false;
  constructor(readonly url: string) {
    sockets.push(this);
  }
  close() {
    this.closed = true;
  }
  say(frame: unknown) {
    this.onmessage?.({ data: JSON.stringify(frame) });
  }
}

const batch = (frame_id: number, over: Record<string, unknown> = {}) => ({
  v: 4,
  model_id: "det",
  camera_id: "main",
  frame_id,
  ts_ms: 1000 + frame_id,
  frame_width: 1280,
  frame_height: 720,
  detections: [
    { bbox: { x: 1, y: 2, width: 3, height: 4 }, class_label: "person", confidence: 0.9, track_id: 7 },
  ],
  ...over,
});

const latest = () => useDetectionsStore.getState().latest;

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("window", {});
  vi.stubGlobal("location", { protocol: "http:", host: "192.168.4.1:8080" });
  vi.stubGlobal("WebSocket", FakeSocket);
});

afterEach(() => {
  sockets.length = 0;
  vi.useRealTimers();
  vi.unstubAllGlobals();
  useDetectionsStore.getState().clear();
});

describe("the ground station's fleet detections", () => {
  it("draws only the selected drone's versioned batches and clears on stop", async () => {
    const stop = connectFleetDetections("drone-0001");
    await vi.advanceTimersByTimeAsync(0);
    expect(sockets.map((s) => s.url)).toEqual([
      "ws://192.168.4.1:8080/api/v1/ground-station/fleet/detections/ws",
    ]);
    const [socket] = sockets;

    socket.say({ device_id: "drone-0002", batch: batch(1) });
    socket.say({ device_id: "drone-0001", batch: batch(2, { v: undefined }) });
    socket.say({ device_id: "drone-0001", batch: null });
    socket.say([]);
    socket.onmessage?.({ data: "{ not json" });
    expect(latest()).toBeNull();

    socket.say({ device_id: "drone-0001", batch: batch(3) });
    expect(latest()?.frameId).toBe(3);
    expect(latest()?.detections[0].classLabel).toBe("person");

    stop();
    expect(socket.closed).toBe(true);
    expect(latest()).toBeNull();
  });

  it("dials a lost socket again every 3 s, however often it fails", async () => {
    const stop = connectFleetDetections("drone-0001");
    await vi.advanceTimersByTimeAsync(0);
    for (let lost = 1; lost <= 4; lost++) {
      sockets[lost - 1].onclose?.();
      await vi.advanceTimersByTimeAsync(2999);
      expect(sockets).toHaveLength(lost);
      await vi.advanceTimersByTimeAsync(1);
      expect(sockets).toHaveLength(lost + 1);
    }
    stop();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(sockets).toHaveLength(5);
  });
});
