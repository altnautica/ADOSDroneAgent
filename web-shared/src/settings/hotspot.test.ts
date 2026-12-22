import { describe, expect, it } from "vitest";

import { hotspotToggle } from "./hotspot";

describe("hotspotToggle", () => {
  it("asks before enabling over a connected Wi-Fi client, or one whose state is not read", () => {
    expect(hotspotToggle(true, { connected: true })).toEqual({ kind: "confirm" });
    expect(hotspotToggle(true, null)).toEqual({ kind: "confirm" });
  });

  it("commits enabling with no client link, and disabling always", () => {
    expect(hotspotToggle(true, { connected: false })).toEqual({ kind: "commit", enabled: true });
    expect(hotspotToggle(false, { connected: true })).toEqual({ kind: "commit", enabled: false });
    expect(hotspotToggle(false, null)).toEqual({ kind: "commit", enabled: false });
  });
});
