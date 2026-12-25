// @vitest-environment happy-dom
// The operator link to the pilot belongs to the shell: opening another screen
// keeps its heartbeat going, and neither an overlay nor a screen that fails
// takes the flight screen or that link down with it.

import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CockpitShell } from "@/components/shell/cockpit-shell";
import { usePilotLinkStore } from "@/lib/pilot-link";
import { useNavStore } from "@/stores/nav-store";

vi.setConfig({ testTimeout: 30_000 });

vi.mock("@/hooks/use-status-poll", () => ({ useStatusPoll: () => undefined }));
vi.mock("@/hooks/use-flight-telemetry", () => ({ useFlightTelemetryPoll: () => undefined, useFlightTelemetryFast: () => undefined }));
vi.mock("@/components/shell/menu-rail", () => ({ MenuRail: () => null }));
vi.mock("@/components/shell/quick-menu", () => ({
  QuickMenu: () => {
    throw new Error("menu failed");
  },
}));
vi.mock("@ados/web-shared/ws-ticket-mint.ts", () => ({ mintWsTicket: async () => null }));
vi.mock("@ados/web-shared/use-profile.ts", () => ({
  useNodeIdentity: () => ({ profile: "drone", role: null }),
  useProfile: () => "drone",
}));
vi.mock("@/nav/registry", () => {
  const Broken = () => {
    throw new Error("screen failed");
  };
  const screens = [
    { id: "feed", title: "Feed", kind: "tab", fullBleed: true, render: () => createElement("button", { "data-testid": "stop" }) },
    { id: "link", title: "Link", kind: "detail", render: () => createElement("div", { "data-testid": "link-screen" }) },
    { id: "broken", title: "Broken", kind: "detail", render: () => createElement(Broken) },
  ];
  return {
    getScreen: (id: string) => screens.find((s) => s.id === id) ?? screens[0],
    homeTabFor: () => "feed",
    tabScreens: () => [screens[0]],
  };
});

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const sent: { op: string }[] = [];
let sockets = 0;
class FakeSocket {
  static OPEN = 1;
  readyState = 1;
  bufferedAmount = 0;
  onopen: (() => void) | null = null;
  onmessage: ((m: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  private alive: ReturnType<typeof setInterval>;
  constructor() {
    sockets += 1;
    queueMicrotask(() => this.onopen?.());
    this.alive = setInterval(() => this.onmessage?.({ data: '{"kind":"keepalive"}' }), 1000);
  }
  send(text: string): void {
    sent.push(JSON.parse(text) as { op: string });
  }
  close(): void {
    clearInterval(this.alive);
    this.onclose?.();
  }
}

let host: HTMLDivElement;
let root: Root;
const has = (id: string) => host.querySelector(`[data-testid="${id}"]`) !== null;
const heartbeats = () => sent.filter((f) => f.op === "hb").length;
const pass = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));

beforeEach(async () => {
  vi.useFakeTimers();
  vi.spyOn(console, "error").mockImplementation(() => {});
  vi.stubGlobal("WebSocket", FakeSocket);
  vi.stubGlobal("fetch", async () => Response.json({}));
  sent.length = 0;
  sockets = 0;
  useNavStore.setState({ activeTabId: "feed", detailStack: [], quickMenuOpen: false });
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => root.render(createElement(CockpitShell, { input: { buttonsConnected: false, gamepadConnected: false, wakeHeld: false } })));
  await pass(0);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("the pilot link while the operator is off the flight screen", () => {
  it("keeps one socket and its heartbeat, and says goodbye only when the cockpit goes", async () => {
    expect(usePilotLinkStore.getState().link).toBe("connected");
    await act(async () => useNavStore.setState({ detailStack: ["link"] }));
    expect(has("link-screen")).toBe(true);
    expect(has("stop")).toBe(false);
    const before = heartbeats();
    await pass(15_000);
    expect(heartbeats() - before).toBe(15);
    expect(sent.some((f) => f.op === "bye")).toBe(false);
    expect(sockets).toBe(1);
    await act(async () => root.render(null));
    expect(sent[sent.length - 1].op).toBe("bye");
  });

  it("survives a screen that fails", async () => {
    await act(async () => useNavStore.setState({ detailStack: ["broken"] }));
    expect(host.querySelector('[role="alert"]')).not.toBeNull();
    await pass(3000);
    expect(usePilotLinkStore.getState().link).toBe("connected");
    await act(async () => useNavStore.setState({ detailStack: [] }));
    expect(has("stop")).toBe(true);
    expect(sockets).toBe(1);
  });
});

describe("an overlay that fails", () => {
  it("says so over the flight screen, closes, and leaves the link up", async () => {
    await act(async () => useNavStore.setState({ quickMenuOpen: true }));
    await pass(0);
    expect(document.body.querySelector('[role="alert"]')).not.toBeNull();
    expect(has("stop")).toBe(true);
    await act(async () => document.body.querySelector<HTMLButtonElement>('button[aria-label="Close"]')!.click());
    expect(useNavStore.getState().quickMenuOpen).toBe(false);
    expect(document.body.querySelector('[role="alert"]')).toBeNull();
    expect(has("stop")).toBe(true);
    expect(usePilotLinkStore.getState().link).toBe("connected");
    expect(sockets).toBe(1);
  });
});
