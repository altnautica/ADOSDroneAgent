// @vitest-environment happy-dom
// Stop swarm on the onboard cockpit: a ground station sends the stop and a
// Pause to every slot through its relay, and each slot reads stopped only on
// its own proof. A drone's cockpit reaches only itself and says so.

import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const identity = vi.hoisted(() => ({ profile: "ground_station" }));
vi.mock("@ados/web-shared/use-profile.ts", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  useNodeIdentity: () => ({ profile: identity.profile, role: null }),
}));

import { SwarmStopButton } from "@/components/feed/cockpit/swarm-stop";
import { useSwarmStopStore } from "@/stores/swarm-stop-store";
import { STOP_CONFIRM_MS } from "@ados/web-shared/hud/swarm-stop.ts";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const RELAY = "/api/v1/ground-station/relay-proxy";
let host: HTMLDivElement;
let root: Root;
let posts: string[];
/** The table the node serves, and what each POST answers ("never": nothing). */
let table: Record<string, unknown>;
let answers: Record<string, unknown>;

const row = (slot: number, over: Record<string, unknown> = {}) => ({
  slot, device_id: `d${slot}`, airborne: true, ghost: false, age_ms: 100, stop_latched: false, stop_epoch: 4, ...over,
});
const later = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
const q = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`);
const state = (slot: number) => q(`swarm-stop-slot-${slot}`)?.dataset.state;

async function mount(): Promise<void> {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => root.render(createElement(SwarmStopButton, { compact: false })));
  await later(0);
}

beforeEach(() => {
  vi.useFakeTimers();
  identity.profile = "ground_station";
  posts = [];
  table = {
    fleet_id: 1,
    slot: 0,
    swarm_stop: { latched: false, epoch: 4 },
    own: null,
    slots: [1, 2].map((slot) => ({ slot, device_id: `d${slot}` })),
    neighbors: [row(1)],
  };
  const ok = { ok: true, epoch: 5, on_air: true };
  answers = {
    "/api/swarm/stop": ok,
    "/api/swarm/resume": { ok: true, epoch: 6, on_air: true },
    "/api/command": { status: "ok", via: "pilot" },
    [`${RELAY}/d1/api/swarm/stop`]: ok,
    [`${RELAY}/d1/api/command`]: { status: "ok", via: "pilot" },
    [`${RELAY}/d2/api/swarm/stop`]: "never",
    [`${RELAY}/d2/api/command`]: "never",
  };
  vi.stubGlobal("fetch", (path: string, init?: RequestInit) => {
    const post = init?.method === "POST";
    if (post) posts.push(`${path} ${(JSON.parse(String(init?.body)) as { cmd?: string }).cmd ?? ""}`.trim());
    const answer = post ? answers[path] : table;
    if (answer === "never" || answer === undefined) return new Promise<Response>(() => {});
    return Promise.resolve(new Response(JSON.stringify(answer), { status: 200 }));
  });
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  useSwarmStopStore.setState({ view: null, readAt: 0, run: null });
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("Stop swarm on a ground station", () => {
  it("goes to every slot on one press; the silent one reads not confirmed while the other is stopped", async () => {
    await mount();
    await act(async () => q("swarm-stop")!.click());
    await later(0);
    expect([...posts].sort()).toEqual([
      "/api/swarm/stop",
      `${RELAY}/d1/api/command pausemission`,
      `${RELAY}/d1/api/swarm/stop`,
      `${RELAY}/d2/api/command pausemission`,
      `${RELAY}/d2/api/swarm/stop`,
    ]);
    expect(state(1)).toBe("confirmed");
    expect(state(2)).toBe("waiting");

    await later(STOP_CONFIRM_MS + 500);
    expect(state(1)).toBe("confirmed");
    expect(state(2)).toBe("not_confirmed");
    expect(q("swarm-stop-panel")!.textContent).toContain("1 of 2 slots confirmed stopped");
    expect(q("swarm-stop")).not.toBeNull();
  });

  it("clears the stop only through Resume, which asks first and then hands each drone back", async () => {
    table = { ...table, swarm_stop: { latched: true, epoch: 5 }, neighbors: [row(1, { stop_latched: true, stop_epoch: 5 })] };
    answers[`${RELAY}/d2/api/command`] = { status: "error", via: "pilot", message: "pilot refused swarm_resume: not_armed" };
    await mount();
    await act(async () => q("swarm-stop-details")!.click());
    await act(async () => q("swarm-resume")!.click());
    expect(posts).toEqual([]);
    await act(async () => q("swarm-resume-confirm")!.click());
    await later(0);
    expect(posts).toEqual([
      "/api/swarm/resume",
      `${RELAY}/d1/api/command swarmresume`,
      `${RELAY}/d2/api/command swarmresume`,
    ]);
  });
});

describe("Stop swarm on a drone", () => {
  beforeEach(() => {
    identity.profile = "drone";
    table = { ...table, slot: 1, slots: [], own: { airborne: true }, neighbors: [row(2, { device_id: null })] };
  });

  it("stops itself, and judges the others by their beacons", async () => {
    await mount();
    await act(async () => q("swarm-stop")!.click());
    await later(0);
    expect([...posts].sort()).toEqual(["/api/command pausemission", "/api/swarm/stop"]);
    expect(state(1)).toBe("confirmed");

    // Slot 2 took the latch over the radio, but nothing here can pause it.
    table = { ...table, neighbors: [row(2, { device_id: null, stop_latched: true, stop_epoch: 5 })] };
    await later(STOP_CONFIRM_MS + 500);
    expect(state(2)).toBe("not_confirmed");
    // On the ground there is nothing to pause.
    table = { ...table, neighbors: [row(2, { device_id: null, stop_latched: true, stop_epoch: 5, airborne: false })] };
    await later(1000);
    expect(state(2)).toBe("confirmed");
  });

  it("is not offered to a drone that is in no swarm", async () => {
    table = { ...table, neighbors: [] };
    await mount();
    expect(q("swarm-stop")).toBeNull();
  });
});
