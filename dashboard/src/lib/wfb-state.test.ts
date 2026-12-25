import { describe, expect, it } from "vitest";

import { wfbAdapterMissing, wfbMeasured, wfbStale, wfbStateBadge } from "@/lib/wfb-state";

describe("WFB state badge", () => {
  it("treats stale as a known warning state with dimmed values", () => {
    expect(wfbStateBadge("stale")).toEqual({ label: "Stale", variant: "warning" });
    expect(wfbStale("stale")).toBe(true);
    expect(wfbStale("connected")).toBe(false);
  });

  it("names the live states in words, never the wire code", () => {
    expect(wfbStateBadge("connected")).toEqual({ label: "Connected", variant: "success" });
    expect(wfbStateBadge("rf_unverified")?.variant).toBe("warning");
    expect(wfbStateBadge("bogus")).toEqual({ label: "Unrecognised", variant: "neutral" });
  });

  it("claims nothing for an unknown state (agent down)", () => {
    expect(wfbStateBadge("unknown")).toBeNull();
  });
});

describe("wfbMeasured", () => {
  it("is false when nothing was decoded or the radio is deaf", () => {
    expect(wfbMeasured({ packets_received: 0 })).toBe(false);
    expect(wfbMeasured({ packets_received: 50, link_diag: "deaf" })).toBe(false);
    expect(wfbMeasured({ packets_received: 50, link_diag: "healthy" })).toBe(true);
    expect(wfbMeasured(null)).toBe(false);
  });
});

describe("receiver states", () => {
  it("names a searching or blocked receiver instead of Unrecognised", () => {
    expect(wfbStateBadge("searching")).toEqual({ label: "Searching", variant: "info" });
    expect(wfbStateBadge("blocked_unpaired")).toEqual({ label: "No pairing key", variant: "warning" });
    expect(wfbStateBadge("reg_blocked")).toEqual({ label: "Blocked by region rules", variant: "warning" });
  });

  it("reads a missing adapter from the two states that mean one", () => {
    expect(wfbAdapterMissing("absent")).toBe(true);
    expect(wfbAdapterMissing("no_adapter")).toBe(true);
    expect(wfbAdapterMissing("searching")).toBe(false);
    expect(wfbAdapterMissing("stale")).toBe(false);
  });
});
