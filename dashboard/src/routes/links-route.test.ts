import { environmentManager, focusManager, QueryClient, QueryObserver } from "@tanstack/react-query";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import "@ados/web-shared/i18n.ts";

import { InviteCard } from "@/components/fleet/invite-card";
import { fleetInviteQuery, fleetIsLive, fleetMembersQuery, inviteSecondsLeft } from "@/lib/fleet-links";
import { downloadNewJoinFile } from "@/lib/join-file";
import { navGroups } from "@/lib/nav-items";
import { FleetView } from "@/routes/links-route";
import type {
  FleetInvite,
  FleetMember,
  FleetMembers,
  HotspotView,
  JoinFile,
} from "@ados/web-shared/api/fleet-links.ts";

const NOW = 1_800_000_000_000;

function member(slot: number, over: Partial<FleetMember> = {}): FleetMember {
  const id = String(slot).padStart(4, "0");
  return {
    slot,
    device_id: `drone-${id}`,
    name: `ados-${id}`,
    bearer: "wifi",
    ap_id: slot % 2 ? "a" : "b",
    via_router: false,
    group: null,
    signal_dbm: -58,
    rx_mbps: 120,
    retry_pct: 1,
    tier: "grid",
    tier_pinned: false,
    focus: false,
    moving: false,
    armed: false,
    battery_pct: null,
    system_id: slot,
    system_id_conflict: false,
    detections_hz: 10,
    last_seen_ms: NOW,
    video: { grid_path: `d${slot}-grid`, main_path: `d${slot}-main`, grid_kbps: 800, main_kbps: null, last_frame_age_ms: 40 },
    ...over,
  };
}

const UNKNOWN: Partial<FleetMember> = {
  bearer: "none",
  ap_id: null,
  signal_dbm: null,
  rx_mbps: null,
  retry_pct: null,
  armed: null,
  system_id: null,
  detections_hz: null,
  last_seen_ms: null,
  video: { grid_path: null, main_path: null, grid_kbps: null, main_kbps: null, last_frame_age_ms: null },
};

function hotspot(over: Partial<HotspotView> = {}): HotspotView {
  return {
    id: "a",
    iface: "wlan1",
    bssid: null,
    channel: 36,
    width_mhz: 80,
    standard: "ac",
    up: true,
    error: null,
    stations: 12,
    max_stations: 13,
    busy_pct: 31,
    ...over,
  };
}

function fleet(over: Partial<FleetMembers> = {}): FleetMembers {
  return {
    v: 1,
    selected: null,
    summary: { drones: 24, wifi: 23, rtl: 0, offline: 1, focus_used: 1, focus_max: 4 },
    hotspots: [hotspot()],
    router: null,
    radio_groups: [],
    reserved: [],
    members: Array.from({ length: 24 }, (_, i) => member(i + 1)),
    ...over,
  };
}

const view = (f: FleetMembers, staleS: number | null = null) =>
  renderToStaticMarkup(createElement(FleetView, { fleet: f, staleS, nodeMs: NOW }));

/** The text of each cell of one drone's row. */
function cells(html: string, slot: number): string[] {
  const row = html.split(`data-slot="${slot}"`)[1]!.split("</tr>")[0]!;
  return row
    .split(/<t[dh]\b[^>]*>/)
    .slice(1)
    .map((c) => c.replace(/<[^>]*>/g, ""));
}

function invite(over: Partial<FleetInvite> = {}): FleetInvite {
  return { active: true, expires_at: NOW / 1000 + 3 * 3600, uses: 2, max_uses: 24, joined: [], ...over };
}

const inviteCard = (i: FleetInvite) =>
  renderToStaticMarkup(
    createElement(InviteCard, {
      invite: i,
      secondsLeft: 3 * 3600,
      networkChoice: null,
      onNewFile: async () => {},
      onRevoke: async () => {},
    }),
  );

const reply = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

describe("Links page", () => {
  it("is in the sidebar of a ground station and of no other node", () => {
    const has = (p: Parameters<typeof navGroups>[0]) => navGroups(p, "direct").profileItems.some((i) => i.to === "/links");
    expect(has("ground_station")).toBe(true);
    expect(has("drone")).toBe(false);
    expect(has("visor")).toBe(false);
  });

  it("lists 24 drones, and shows a dash for every value the station could not read", () => {
    const members = fleet().members.map((m) => (m.slot === 7 ? { ...m, ...UNKNOWN } : m));
    const html = view(fleet({ members }));
    expect(html.match(/data-slot=/g)).toHaveLength(24);
    expect(cells(html, 1)).toEqual(["1ados-0001", "Wi-Fi A", "-58 dBm", "120.0 Mbps", "1%", "Grid", "800 kbps", "10 Hz", "Now"]);
    expect(cells(html, 7)).toEqual(["7ados-0007", "Offline", "—", "—", "—", "Grid", "—", "—", "—"]);
  });

  it("tells a measured zero and a stopped picture from an unknown", () => {
    const video = member(1).video;
    const html = view(
      fleet({
        members: [
          member(1, { video: { ...video, grid_kbps: 0 }, retry_pct: 0 }),
          member(2, { video: { ...video, last_frame_age_ms: 9_400 } }),
          member(3, { video: { ...video, main_kbps: 4000 }, tier: "main", focus: true }),
        ],
      }),
    );
    expect(cells(html, 1)[6]).toBe("No video");
    expect(cells(html, 1)[4]).toBe("0%");
    expect(cells(html, 2)[6]).toBe("800 kbpsstopped 9 s ago");
    expect(cells(html, 3).slice(5, 7)).toEqual(["Main, in focus", "4.8 Mbps"]);
  });

  it("says why a hotspot is down and leaves its unread counts blank", () => {
    const html = view(
      fleet({ hotspots: [hotspot({ up: false, error: "The adapter was unplugged.", stations: null, busy_pct: null })] }),
    );
    expect(html).toContain("The adapter was unplugged.");
    expect(html).toContain("—/13");
    expect(html.match(/data-unknown/g)).toHaveLength(2);
  });

  it("shows a radio card per group only when there are groups", () => {
    expect(view(fleet())).not.toContain("Radio channel");
    const html = view(
      fleet({
        radio_groups: [
          {
            id: "g1",
            channel: 149,
            adapters: [
              { id: "r1", role: "rxtx", up: true },
              { id: "r5", role: "rx", up: false },
            ],
            drones: 1,
            busy_pct: 28,
            loss_pct: null,
          },
        ],
        members: [member(1, { bearer: "rtl", ap_id: null, group: "g1" })],
      }),
    );
    expect(html).toContain("Radio channel 149");
    expect(html).toContain("Sends and receives");
    expect(cells(html, 1)[1]).toBe("Radio 149");
  });

  it("names a removed drone that did not confirm, and why", () => {
    expect(view(fleet())).not.toContain("Removed, not confirmed");
    const reserved = [
      { slot: 7, device_id: "drone-0099", name: "north", reason: "The drone was not heard.", removed_at_ms: NOW },
    ];
    const html = view(fleet({ members: [], reserved }));
    expect(html).toContain("Removed, not confirmed");
    expect(html).toContain("Slot 7, north");
    expect(html).toContain("The drone was not heard.");
  });

  it("keeps the last table after a failed poll and marks it stale", () => {
    const html = view(fleet(), 12);
    expect(html).toContain("These readings are 12s old.");
    expect(html).toContain('data-stale="true"');
    expect(html.match(/data-slot=/g)).toHaveLength(24);
    expect(view(fleet())).not.toContain("readings are");
  });
});

describe("Links polling", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    // React Query never polls where it finds no window.
    environmentManager.setIsServer(() => false);
  });
  afterEach(() => {
    focusManager.setFocused(undefined);
    environmentManager.setIsServer(() => true);
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("reads once a second, stops while hidden, reads again on return and keeps its data through a failure", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { refetchOnWindowFocus: false, retry: 1 } } });
    client.mount();
    let up = true;
    const fetchMock = vi.fn(async () => (up ? reply(200, fleet()) : reply(503, { detail: "starting" })));
    vi.stubGlobal("fetch", fetchMock);
    focusManager.setFocused(true);
    const observer = new QueryObserver(client, fleetMembersQuery);
    const stop = observer.subscribe(() => undefined);

    await vi.advanceTimersByTimeAsync(3_100);
    expect(fetchMock).toHaveBeenCalledTimes(4);

    focusManager.setFocused(false);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(fetchMock).toHaveBeenCalledTimes(4);
    focusManager.setFocused(true);
    await vi.advanceTimersByTimeAsync(10);
    expect(fetchMock).toHaveBeenCalledTimes(5);
    expect(fleetIsLive(observer.getCurrentResult(), Date.now())).toBe(true);

    up = false;
    await vi.advanceTimersByTimeAsync(1_100);
    const failed = observer.getCurrentResult();
    expect(fleetIsLive(failed, Date.now())).toBe(false);
    expect(failed.data?.members).toHaveLength(24);

    up = true;
    await vi.advanceTimersByTimeAsync(1_100);
    expect(fleetIsLive(observer.getCurrentResult(), Date.now())).toBe(true);
    stop();
    client.unmount();
    client.clear();
  });
});

describe("adding drones", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("shows the time left, the uses and the newest drone first", () => {
    const html = inviteCard(
      invite({
        joined: [
          { device_id: "drone-0001", name: "ados-0001", slot: 1, at_ms: NOW - 60_000 },
          { device_id: "drone-0002", name: "ados-0002", slot: 2, at_ms: NOW - 1_000 },
        ],
      }),
    );
    expect(html).toContain("3h 0m");
    expect(html).toContain("2/24");
    expect(html.indexOf("Slot 2, ados-0002")).toBeLessThan(html.indexOf("Slot 1, ados-0001"));
    expect(html).toContain("bootfs");
  });

  it("keeps a used-up invite until it ends, and shows none once expired or revoked", () => {
    const usedUp = invite({ active: false, uses: 24 });
    expect(inviteSecondsLeft(usedUp, NOW)).toBe(3 * 3600);
    expect(inviteCard(usedUp)).toContain("Every use is taken");
    expect(inviteCard(invite())).not.toContain("Every use is taken");
    expect(inviteSecondsLeft(invite({ expires_at: NOW / 1000 - 1 }), NOW)).toBeNull();
    expect(inviteSecondsLeft(invite({ active: false, expires_at: null, uses: 0, max_uses: 0 }), NOW)).toBeNull();
  });

  it("downloads the minted file and keeps its token nowhere", async () => {
    const file: JoinFile = {
      v: 1,
      ssid: "ados-test",
      psk: "synthetic-passphrase",
      country: "IN",
      gs_device_id: "ground-0001",
      gs_addr: "192.168.4.1",
      gs_key: "0c".repeat(32),
      token: "ab".repeat(32),
      expires_at: NOW / 1000 + 86_400,
      max_uses: 24,
    };
    const fetchMock = vi.fn(async (_url: string, init: RequestInit) =>
      init.method === "POST" ? reply(200, file) : reply(200, invite()),
    );
    vi.stubGlobal("fetch", fetchMock);
    const storage = { getItem: () => null, setItem: vi.fn(), removeItem: vi.fn() };
    vi.stubGlobal("localStorage", storage);
    vi.stubGlobal("sessionStorage", storage);
    const logs = (["log", "info", "warn", "error", "debug"] as const).map((k) =>
      vi.spyOn(console, k).mockImplementation(() => undefined),
    );
    const anchor = { href: "", download: "", click: vi.fn() };
    vi.stubGlobal("document", { createElement: () => anchor });
    const blobs: Blob[] = [];
    vi.spyOn(URL, "createObjectURL").mockImplementation((b) => {
      blobs.push(b as Blob);
      return "blob:join";
    });
    const revoked = vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => undefined);

    expect(await downloadNewJoinFile("router")).toBe("ados-test");
    expect(JSON.parse(String(fetchMock.mock.calls[0]![1].body))).toEqual({ network: "router" });
    const client = new QueryClient();
    await client.fetchQuery(fleetInviteQuery);

    expect(anchor.download).toBe("ados-join.json");
    expect(anchor.click).toHaveBeenCalledTimes(1);
    expect(JSON.parse(await blobs[0]!.text())).toEqual(file);
    expect(revoked).toHaveBeenCalledWith("blob:join");
    expect(storage.setItem).not.toHaveBeenCalled();
    for (const log of logs) expect(log).not.toHaveBeenCalled();
    const cached = JSON.stringify([
      client.getQueryCache().getAll().map((q) => q.state),
      client.getMutationCache().getAll().map((m) => m.state),
    ]);
    expect(cached).not.toContain(file.token);
    client.clear();
  });
});
