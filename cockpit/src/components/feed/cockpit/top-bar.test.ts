// @vitest-environment happy-dom
// The top bar as it renders: the link cell reads the newest vehicle frame the
// cockpit holds, so a ground station (whose status carries no heartbeat age)
// with fresh pilot frames reads a live link.

import { createElement, type ComponentType } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it } from "vitest";

import { BottomRow } from "@/components/feed/cockpit/cockpit-zones";
import { TopBar } from "@/components/feed/cockpit/top-bar";
import { linkCell, TOP_BAR_LINK } from "@/lib/flight-layout";
import type { VehicleState } from "@/lib/types";
import { parsePilotState } from "@ados/web-shared/hud/cockpit-frames.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { INITIAL_FLIGHT_STATE, useFlightStore } from "@/stores/flight-store";
import { useNavStreamStore } from "@/stores/nav-stream-store";
import { useStatusStore } from "@/stores/status-store";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

let host: HTMLDivElement;
let root: Root;

async function render(component: ComponentType<{ compact?: boolean; short?: boolean }> = TopBar): Promise<HTMLElement> {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => root.render(createElement(component)));
  return host.querySelector('[data-zone="link"]') as HTMLElement;
}

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  useNavStreamStore.getState().clear();
  useFlightStore.setState({ ...INITIAL_FLIGHT_STATE });
  useStatusStore.setState({ status: null, battery: null });
});

describe("the top bar's link cell", () => {
  it("a ground station with fresh pilot frames and no heartbeat age reads a live link", async () => {
    // A ground station's status carries no heartbeat age; none is set here.
    const data = parsePilotState({ owner: "idle", control_mode: "ados", profile: "normal", avoid: "brake", armed: false, landed: true, vehicle_class: "multirotor", readiness: [], plan_ned: [] })!;
    useNavStreamStore.setState({ pilot: { data, at: Date.now() - 300 } });
    const link = await render();
    expect(link.dataset.severity).toBe("ok");
    expect(link.textContent).not.toContain(linkCell(null).text);
  });

  it("fresh live telemetry alone reads a live link", async () => {
    useFlightStore.setState({ lastLiveAt: performance.now() - 200 });
    const link = await render();
    expect(link.dataset.severity).toBe("ok");
  });

  it("with no frame and no heartbeat it reads no link", async () => {
    const link = await render();
    expect(link.dataset.severity).toBe("critical");
    expect(link.textContent).toContain(linkCell(null).text);
  });
});

describe("vehicle readouts against stale telemetry", () => {
  const flying = {
    telemetry: {
      armed: true,
      position: { lat: 47, lon: 8, alt_msl: 500, alt_rel: 42, heading: 0 },
      velocity: { groundspeed: 5.5, airspeed: null, climb: -1.2 },
      battery: { voltage: 22.2, current: 4, remaining: 63 },
      home_distance: 120,
    } as unknown as VehicleState,
    live: true,
  };

  it("the battery reads its percentage live, and a dimmed dash once the telemetry stops", async () => {
    useFlightStore.setState({ ...flying, lastLiveAt: performance.now() });
    await render();
    expect(host.querySelector('[data-zone="battery"]')!.textContent).toContain("63%");

    await act(async () => useFlightStore.setState({ live: false }));
    const battery = host.querySelector<HTMLElement>('[data-zone="battery"]')!;
    expect(battery.dataset.stale).toBe("true");
    expect(battery.textContent).not.toContain("63");
    expect(battery.textContent).toContain("—");
  });

  it("the bottom row reads its values live, and dims every one to a dash once the last sample is old", async () => {
    useFlightStore.setState({ ...flying, lastLiveAt: performance.now() });
    await render(BottomRow);
    expect(host.textContent).toContain("42.0");
    expect(host.textContent).toContain("-1.2");

    await act(async () => useFlightStore.setState({ lastLiveAt: performance.now() - 10_000 }));
    for (const key of ["distance", "height", "hspeed", "vspeed"]) {
      const cell = host.querySelector<HTMLElement>(`[aria-label="${specText(`cockpit.readout.${key}`)}"]`)!;
      expect(cell.dataset.stale, key).toBe("true");
      expect(cell.textContent, key).toContain("—");
    }
  });
});

describe("link age format", () => {
  it("reproduces the spec's golden rows", () => {
    for (const [ms, text] of TOP_BAR_LINK.age_format.cases) {
      expect(linkCell(ms).text).toBe(text);
    }
  });
});
