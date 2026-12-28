import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import type { FleetRouterView } from "@ados/web-shared/agent-api.generated.ts";
import { FleetRouterStatus } from "./fleet-router-status";

const ON: FleetRouterView = {
  addr: "192.168.50.10",
  enabled: true,
  iface: "eno1",
  interface: "",
  passphrase_set: true,
  ports: [],
  problem: null,
  ssid: "Field",
  warnings: [],
};
const html = (router: FleetRouterView | null) => renderToStaticMarkup(createElement(FleetRouterStatus, { router, stale: false }));

describe("the fleet router on the Hotspot page", () => {
  it("shows its name and address with nothing to change, and where it is set up", () => {
    const page = html(ON);
    expect(page).toContain("Field");
    expect(page).toContain("192.168.50.10");
    expect(page).toContain("Mission Control");
    expect(page).not.toMatch(/<(button|input|select)/);
  });

  it("says why drones cannot use it", () => {
    const problem = "The router's network has to use the mask 255.255.255.0.";
    expect(html({ ...ON, addr: null, problem }).replaceAll("&#x27;", "'")).toContain(problem);
  });

  it("is absent while the router is off or not read", () => {
    expect(html({ ...ON, enabled: false })).toBe("");
    expect(html(null)).toBe("");
  });
});
