import { describe, expect, it } from "vitest";

import { SYSTEM_ACTION_GESTURE, maxTemp, serviceTone, shortServiceName } from "@/lib/system-ops";

describe("services", () => {
  it("tones failed, running and other units", () => {
    expect(serviceTone({ name: "a", state: "failed" })).toBe("err");
    expect(serviceTone({ name: "a", state: "active", active: true })).toBe("ok");
    expect(serviceTone({ name: "a", state: "inactive" })).toBe("warn");
  });

  it("shortens unit names", () => {
    expect(shortServiceName("ados-video.service")).toBe("video");
  });
});

describe("temperatures", () => {
  it("takes the hottest sensor and null for none", () => {
    expect(maxTemp({ cpu: 61, gpu: 72.5 })).toBe(72.5);
    expect(maxTemp({})).toBeNull();
    expect(maxTemp(undefined)).toBeNull();
  });
});

describe("confirm gates", () => {
  it("guards reboot and service restart, never a plain tap", () => {
    expect(SYSTEM_ACTION_GESTURE.reboot).toBe("guarded");
    expect(SYSTEM_ACTION_GESTURE["restart-service"]).toBe("guarded");
  });
});
