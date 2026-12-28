// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import "@ados/web-shared/i18n.ts";

import { FleetRouterCard } from "@/components/network/fleet-router-card";
import { fleetRouterQuery } from "@/lib/fleet-router";
import type { FleetRouterView } from "@ados/web-shared/agent-api.generated.ts";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const ON: FleetRouterView = {
  addr: "192.168.50.10",
  enabled: true,
  iface: "eno1",
  interface: "",
  passphrase_set: true,
  ports: [{ addr: "192.168.50.10", mac: "02:00:00:00:00:0a", name: "eno1" }],
  problem: null,
  ssid: "Field",
  warnings: [],
};
const STRANDED = "The 3 drones that joined before this change cannot reach the router any more.";

const reply = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

let node: { view: FleetRouterView; personal: boolean; up: boolean; put: (body: unknown) => Response };
let sent: unknown[];
let host: HTMLDivElement;
let root: Root;
let client: QueryClient;

beforeEach(() => {
  vi.useFakeTimers();
  node = { view: ON, personal: false, up: true, put: () => reply(200, node.view) };
  sent = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (url === "/api/status") return reply(200, { host_kind: node.personal ? "personal" : "appliance" });
    if (!node.up) throw new TypeError("connection refused");
    if (init.method !== "PUT") return reply(200, node.view);
    const body: unknown = JSON.parse(String(init.body));
    sent.push(body);
    return node.put(body);
  });
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  client.clear();
  host.remove();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const settle = () => act(async () => void (await vi.advanceTimersByTimeAsync(20)));

async function show(over: Partial<typeof node> = {}) {
  Object.assign(node, over);
  await act(async () => root.render(createElement(QueryClientProvider, { client }, createElement(FleetRouterCard))));
  await settle();
}

async function poll() {
  await act(async () => void (await client.refetchQueries({ queryKey: fleetRouterQuery.queryKey })));
  await settle();
}

const field = (id: string) => host.querySelector<HTMLInputElement>(`#fleet-router-${id}`)!;

async function type(id: string, value: string) {
  const input = field(id);
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

const button = (name: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === name)!;
async function press(target: HTMLElement) {
  await act(async () => target.click());
  await settle();
}

describe("the fleet router's settings", () => {
  it("shows the address to reserve and that a passphrase is set, never one", async () => {
    await show();
    expect(field("ssid").value).toBe("Field");
    expect(field("passphrase").value).toBe("");
    expect(host.textContent).toContain("A passphrase is set.");
    expect(host.textContent).toContain("192.168.50.10");
    expect(host.textContent).toContain("Reserve this address in the router.");
    expect(host.querySelector("select")).toBeNull();
    expect(button("Save").disabled).toBe(true);
  });

  it("names only the address the warning asks for once this computer has another", async () => {
    const moved = "The address changed from 192.168.50.9 to 192.168.50.10. Reserve 192.168.50.9 for it in the router.";
    await show({ view: { ...ON, warnings: [moved] } });
    expect(host.textContent).toContain(moved);
    expect(host.textContent).not.toContain("Reserve this address");
  });

  it("says what keeps drones from the router, and offers the port once there are several", async () => {
    const problem = "Several wired ports are connected. Choose the one the router is on.";
    const ports = [...ON.ports, { addr: null, mac: "02:00:00:00:00:0b", name: "eno2" }];
    await show({ view: { ...ON, addr: null, iface: null, problem, ports } });
    expect(host.querySelector('[role="alert"]')?.textContent).toBe(problem);
    expect([...host.querySelectorAll("option")].map((o) => o.textContent)).toEqual([
      "Find it automatically",
      "eno1 (192.168.50.10)",
      "eno2 (no address)",
    ]);
  });

  it("sends the change alone and shows what the save warned of through later polls", async () => {
    await show({
      put: () => {
        node.view = { ...ON, ssid: "Field 2" };
        return reply(200, { ...node.view, warnings: [STRANDED] });
      },
    });
    await type("ssid", "Field 2");
    await type("passphrase", "synthetic-pass");
    await press(button("Save"));
    expect(sent).toEqual([{ ssid: "Field 2", passphrase: "synthetic-pass" }]);
    expect(field("passphrase").value).toBe("");
    expect(host.textContent).toContain(STRANDED);
    await poll();
    expect(field("ssid").value).toBe("Field 2");
    expect(host.textContent).toContain(STRANDED);
  });

  it("keeps the form and the draft while the node restarts", async () => {
    await show({ personal: true });
    await type("ssid", "Field 3");
    node.up = false;
    await poll();
    expect(host.textContent).toContain("Stale");
    expect(field("ssid").value).toBe("Field 3");
    node.up = true;
    await poll();
    expect(host.textContent).not.toContain("Stale");
    expect(field("ssid").value).toBe("Field 3");
  });

  it("keeps the draft when the node refuses it", async () => {
    await show({ put: () => reply(400, { detail: { error: { code: "E_ROUTER_INVALID_CONFIG", message: "no" } } }) });
    await type("ssid", "Field 4");
    await press(button("Save"));
    expect(sent).toHaveLength(1);
    expect(field("ssid").value).toBe("Field 4");
    expect(button("Save").disabled).toBe(false);
  });

  it("asks before the router is switched off", async () => {
    await show();
    await press(host.querySelector<HTMLElement>('[role="switch"]')!);
    await press(button("Save"));
    expect(sent).toEqual([]);
    await press(button("Turn off"));
    expect(sent).toEqual([{ enabled: false }]);
  });

  it("says that switching it on opens a personal computer to the network", async () => {
    const off = { ...ON, addr: null, iface: null, enabled: false };
    await show({ personal: true, view: off });
    expect(host.textContent).not.toContain("opens this ground station");
    await press(host.querySelector<HTMLElement>('[role="switch"]')!);
    expect(host.textContent).toContain("opens this ground station");
  });
});
