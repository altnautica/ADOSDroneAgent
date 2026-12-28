// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";

import { DronePicker } from "@/components/shell/drone-picker";
import { useFleetStore } from "@/stores/fleet-store";
import type { FleetMember, FleetMembers } from "@ados/web-shared/api/fleet-links.ts";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

it("names the router as the link of a drone on it", async () => {
  const drone = (slot: number, over: Partial<FleetMember>) =>
    ({ device_id: `drone-${slot}`, name: `ados-${slot}`, armed: false, battery_pct: 80, bearer: "wifi", ...over }) as FleetMember;
  const members = [drone(1, { via_router: true }), drone(2, { via_router: false })];
  useFleetStore.setState({ pickerOpen: true, fleet: { selected: null, members } as FleetMembers });

  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  await act(async () => root.render(createElement(DronePicker)));
  expect(document.body.textContent).toContain("ados-1Router · Battery 80%");
  expect(document.body.textContent).toContain("ados-2Wi-Fi · Battery 80%");
  await act(async () => root.unmount());
  host.remove();
});
