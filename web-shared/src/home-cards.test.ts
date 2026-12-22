import { describe, expect, it } from "vitest";

import type { HardwareCheckItem } from "./agent-api.generated";
import type { FcSnapshot } from "./api/types";
import { fcView, hardwareView, readNotice, videoIdleReason } from "./home-cards";

describe("FC card state", () => {
  const fc = (connected: boolean, hb: string | null = "t") => ({ connected, last_heartbeat: hb }) as FcSnapshot;

  it("waits for the first snapshot", () => {
    expect(fcView(undefined, false, null)).toEqual({ kind: "connecting" });
  });

  it("shows an MSP FC by identity, not as missing", () => {
    expect(fcView(fc(false), true, "betaflight")).toEqual({ kind: "msp", variant: "betaflight" });
    expect(fcView(fc(false), true, null)).toEqual({ kind: "absent" });
  });

  it("flags a MAVLink FC with no heartbeat yet", () => {
    expect(fcView(fc(true, null), true, null)).toEqual({ kind: "mavlink", waiting: true });
    expect(fcView(fc(true), true, null)).toEqual({ kind: "mavlink", waiting: false });
  });
});

describe("video idle reason", () => {
  const base = { pipelineState: "running", isGround: false, wfbPackets: null, haveStreamUrl: true };

  it("has none while the pipeline runs with a stream", () => {
    expect(videoIdleReason(base)).toBeNull();
  });

  it("waits on the drone's WFB stream on a ground station", () => {
    expect(videoIdleReason({ ...base, isGround: true, wfbPackets: 0 })).toBe("waitingForWfb");
    expect(videoIdleReason({ ...base, isGround: true, wfbPackets: 12 })).toBeNull();
  });

  it("names a missing camera or stream", () => {
    expect(videoIdleReason({ ...base, pipelineState: "no_camera" })).toBe("noCamera");
    expect(videoIdleReason({ ...base, haveStreamUrl: false })).toBe("noStream");
    expect(videoIdleReason({ ...base, pipelineState: "ready" })).toBe("pipelineIdle");
  });
});

describe("a card before its data", () => {
  it("says a failed read failed instead of loading for ever", () => {
    expect(readNotice(false, false)).toBe("loading");
    expect(readNotice(false, true)).toBe("failed");
    expect(readNotice(true, true)).toBeNull();
  });
});

describe("hardware check", () => {
  const item = (id: string, required: boolean) => ({ id, required, state: "ok", label: id }) as HardwareCheckItem;

  it("lists required items first and ages the check", () => {
    const check = { items: [item("a", false), item("b", true)], last_run: "2026-01-01T00:00:00Z" };
    const at = Date.parse(check.last_run);
    expect(hardwareView(check, at + 60_000)).toMatchObject({ lastRunMs: at, stale: false });
    expect(hardwareView(check, at).items.map((i) => i.id)).toEqual(["b", "a"]);
    expect(hardwareView(check, at + 600_000).stale).toBe(true);
    expect(hardwareView(undefined, 0)).toEqual({ items: [], lastRunMs: null, stale: false });
  });
});
