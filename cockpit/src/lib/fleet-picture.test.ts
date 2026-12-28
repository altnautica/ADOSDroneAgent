import { describe, expect, it } from "vitest";

import { asksBeforeLeaving, fleetPicture, linkOf } from "@/lib/fleet-picture";
import { selectedMember } from "@/stores/fleet-store";
import type { FleetMember, FleetMembers } from "@ados/web-shared/api/fleet-links.ts";

function member(slot: number, over: Partial<FleetMember> = {}): FleetMember {
  const nn = String(slot).padStart(2, "0");
  return {
    device_id: `drone-00${nn}`,
    armed: false,
    video: { grid_path: `d${nn}-grid`, main_path: `d${nn}-main`, grid_kbps: null, main_kbps: null, last_frame_age_ms: null },
    ...over,
  } as FleetMember;
}

describe("the picture a ground station's Feed plays", () => {
  it("is full quality only for the drone in focus", () => {
    const two = member(2);
    expect(fleetPicture(two, "drone-0002")).toBe("d02-main");
    // The focus still held on the drone shown before says nothing of this one.
    expect(fleetPicture(two, "drone-0001")).toBe("d02-grid");
    expect(fleetPicture(two, null)).toBe("d02-grid");
    expect(fleetPicture(null, "drone-0002")).toBeNull();
  });

  it("falls back to what the drone has while it has no full-quality path", () => {
    const radio = member(3, { video: { ...member(3).video, grid_path: "d03-rtl", main_path: null } });
    expect(fleetPicture(radio, "drone-0003")).toBe("d03-rtl");
  });
});

describe("the link the picker names", () => {
  it("is the router only while the drone is on its Wi-Fi", () => {
    expect(linkOf(member(1, { bearer: "wifi", via_router: true }))).toBe("router");
    expect(linkOf(member(1, { bearer: "wifi", via_router: false }))).toBe("wifi");
    expect(linkOf(member(1, { bearer: "rtl", via_router: true }))).toBe("rtl");
    expect(linkOf(member(1, { bearer: "none", via_router: true }))).toBe("none");
  });
});

describe("selecting another drone", () => {
  it("asks before the sticks leave an armed drone, and only then", () => {
    const armed = member(1, { armed: true });
    expect(asksBeforeLeaving(armed, "drone-0002", true)).toBe(true);
    expect(asksBeforeLeaving(armed, "drone-0001", true)).toBe(false);
    expect(asksBeforeLeaving(armed, "drone-0002", false)).toBe(false);
    expect(asksBeforeLeaving(member(1), "drone-0002", true)).toBe(false);
    expect(asksBeforeLeaving(null, "drone-0002", true)).toBe(false);
  });

  it("names nobody while the station has several drones and none chosen", () => {
    const fleet = { selected: null, members: [member(1), member(2)] } as FleetMembers;
    expect(selectedMember(fleet)).toBeNull();
    expect(selectedMember({ ...fleet, selected: "drone-0002" })?.device_id).toBe("drone-0002");
  });
});
