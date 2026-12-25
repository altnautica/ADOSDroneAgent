// @vitest-environment happy-dom
// Take off opens the Launch sheet only for a pilot that flies the aircraft's
// firmware. On another firmware it asks to confirm the flight controller's own
// take-off instead of a launch the pilot would refuse.

import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import { LeftColumn } from "@/components/feed/cockpit/cockpit-zones";
import { usePilotLinkStore } from "@/lib/pilot-link";
import { useCockpitUiStore } from "@/stores/cockpit-ui-store";
import { useConfirmStore } from "@/stores/confirm-store";
import { INITIAL_FLIGHT_STATE, useFlightStore } from "@/stores/flight-store";
import { useNavStreamStore } from "@/stores/nav-stream-store";
import { useStatusStore } from "@/stores/status-store";
import type { GsStatus, VehicleState } from "@/lib/types";
import { parsePilotState } from "@ados/web-shared/hud/cockpit-frames.ts";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
vi.setConfig({ testTimeout: 30_000 });

let host: HTMLDivElement;
let root: Root;

async function pressTakeOff(firmwareOk: boolean): Promise<void> {
  const pilot = parsePilotState({
    owner: "idle",
    control_mode: firmwareOk ? "ados" : "fc_manual",
    profile: "normal",
    avoid: "brake",
    armed: false,
    landed: true,
    vehicle_class: "multirotor",
    readiness: [{ id: "firmware", ok: firmwareOk, severity: "warn", msg: "" }],
    plan_ned: [],
  })!;
  useNavStreamStore.setState({ pilot: { data: pilot, at: Date.now() } });
  usePilotLinkStore.setState({ link: "connected" });
  useStatusStore.setState({ status: { fc_connected: true } as GsStatus });
  useFlightStore.setState({ telemetry: { armed: false } as VehicleState, live: true });
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => root.render(createElement(LeftColumn)));
  await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="left-takeoff"]')!.click());
}

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  useNavStreamStore.getState().clear();
  usePilotLinkStore.setState({ link: "closed" });
  useStatusStore.setState({ status: null });
  useFlightStore.setState({ ...INITIAL_FLIGHT_STATE });
  useCockpitUiStore.setState({ sheet: null });
  useConfirmStore.setState({ pending: null, ack: null });
});

describe("Take off on the left column", () => {
  it("opens the Launch sheet when the pilot flies the firmware", async () => {
    await pressTakeOff(true);
    expect(useCockpitUiStore.getState().sheet).toBe("launch");
    expect(useConfirmStore.getState().pending).toBeNull();
  });

  it("confirms the flight controller's own take-off when it does not", async () => {
    await pressTakeOff(false);
    expect(useCockpitUiStore.getState().sheet).toBeNull();
    expect(useConfirmStore.getState().pending?.skill.id).toBe("takeoff");
  });
});
