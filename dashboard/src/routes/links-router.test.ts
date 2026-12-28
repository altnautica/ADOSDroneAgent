// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import "@ados/web-shared/i18n.ts";

import { joinNetworks } from "@/lib/fleet-links";
import { LinksRoute } from "@/routes/links-route";
import type { RouterView } from "@ados/web-shared/agent-api.generated.ts";
import type { FleetMember, FleetMembers, HotspotView } from "@ados/web-shared/api/fleet-links.ts";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const ROUTER: RouterView = {
  addr: "192.168.50.10",
  aps: [
    { bssid: "02:00:00:00:01:01", down: 0, drones: 5, id: "router-020000000101" },
    { bssid: "02:00:00:00:01:02", down: 1, drones: 1, id: "router-020000000102" },
  ],
  problem: null,
  ssid: "Field",
};

const HOTSPOT = {
  id: "a",
  channel: 36,
  width_mhz: 80,
  up: true,
  error: null,
  stations: 2,
  max_stations: 13,
  busy_pct: 10,
} as HotspotView;

const MEMBER: FleetMember = {
  slot: 1,
  device_id: "drone-0001",
  name: "ados-0001",
  bearer: "wifi",
  ap_id: null,
  via_router: true,
  group: null,
  signal_dbm: -61,
  rx_mbps: 80,
  retry_pct: null,
  tier: "grid",
  tier_pinned: false,
  focus: false,
  moving: false,
  armed: false,
  battery_pct: null,
  system_id: 1,
  system_id_conflict: false,
  detections_hz: null,
  last_seen_ms: null,
  video: { grid_path: "d01-grid", main_path: null, grid_kbps: 800, main_kbps: null, last_frame_age_ms: 40 },
};

const FLEET: FleetMembers = {
  v: 1,
  selected: null,
  summary: { drones: 1, wifi: 1, rtl: 0, offline: 0, focus_used: 0, focus_max: 4 },
  hotspots: [],
  router: ROUTER,
  radio_groups: [],
  members: [MEMBER],
  reserved: [],
};

const reply = (body: unknown) =>
  new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json" } });

let minted: unknown[];
let host: HTMLDivElement;
let root: Root;
let client: QueryClient;

beforeEach(() => {
  vi.useFakeTimers();
  minted = [];
  client = new QueryClient();
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:join");
  vi.spyOn(URL, "revokeObjectURL").mockReturnValue(undefined);
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockReturnValue(undefined);
});

afterEach(async () => {
  await act(async () => root.unmount());
  client.clear();
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const settle = () => act(async () => void (await vi.advanceTimersByTimeAsync(20)));

async function show(fleet: FleetMembers) {
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (url.endsWith("/fleet/members")) return reply(fleet);
    if (url.endsWith("/setup/status")) return reply({ network: { hotspot_ssid: "ADOS-GS-TEST" } });
    if (init.method !== "POST") return reply({ active: false, expires_at: null, uses: 0, max_uses: 0, joined: [] });
    minted.push(JSON.parse(String(init.body)));
    return reply({ ssid: "Field" });
  });
  const page = createElement(MemoryRouter, null, createElement(LinksRoute));
  await act(async () => root.render(createElement(QueryClientProvider, { client }, page)));
  await settle();
}

async function press(name: string) {
  const button = [...document.querySelectorAll("button")].find((b) => b.textContent === name)!;
  await act(async () => button.click());
  await settle();
}

describe("a ground station whose drones use the router", () => {
  it("shows the router in place of the missing hotspot, with the drones on each access point", async () => {
    await show(FLEET);
    const text = host.textContent!;
    expect(text).not.toContain("No hotspot radio is running");
    expect(text).toContain("Field");
    expect(text).toContain("192.168.50.10");
    expect(text).toContain("Access point 02:00:00:00:01:015 drones");
    expect(text).toContain("1 dronevideo lowered 1 step");
    expect(host.querySelector('[data-slot="1"]')!.querySelectorAll("td")[0]!.textContent).toBe("Router");
  });

  it("says why the router cannot be used", async () => {
    const problem = "No wired port has an address from the router. Check the cable between the router and this computer.";
    await show({ ...FLEET, router: { ...ROUTER, addr: null, aps: [], problem }, members: [] });
    expect(host.textContent).toContain(problem);
    expect(host.textContent).toContain("No drones on the router.");
  });

  it("makes the file at once with one network, and asks with two, the router picked", async () => {
    await show(FLEET);
    await press("Add drones");
    expect(minted).toEqual([{ network: "router" }]);

    client.clear();
    await act(async () => root.render(null));
    await show({ ...FLEET, hotspots: [HOTSPOT] });
    await press("Add drones");
    expect(minted).toHaveLength(1);
    const options = [...document.querySelectorAll<HTMLElement>('[role="radio"]')];
    expect(options.map((o) => [o.textContent, o.getAttribute("aria-checked")])).toEqual([
      ["RouterThe file holds the Wi-Fi name Field.", "true"],
      ["HotspotThe file holds the Wi-Fi name ADOS-GS-TEST.", "false"],
    ]);
    await act(async () => options[1]!.click());
    await press("Download the file");
    expect(minted[1]).toEqual({ network: "hotspot" });
  });

  it("offers only the networks that can take a drone now", () => {
    const ids = (over: Partial<FleetMembers>) => joinNetworks({ ...FLEET, ...over }, null).map((n) => n.id);
    expect(ids({ router: { ...ROUTER, problem: "cable" }, hotspots: [HOTSPOT] })).toEqual(["hotspot"]);
    expect(ids({ hotspots: [{ ...HOTSPOT, up: false }] })).toEqual(["router"]);
    expect(ids({ router: null })).toEqual([]);
  });
});
