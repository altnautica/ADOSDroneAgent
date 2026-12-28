import { describe, expect, it } from "vitest";

import type { FleetRouterView } from "../agent-api.generated";
import { choosesPort, routerFaults, routerUpdate } from "./fleet-router";

const OFF: FleetRouterView = {
  addr: null,
  enabled: false,
  iface: null,
  interface: "",
  passphrase_set: false,
  ports: [{ addr: "192.168.50.10", mac: "02:00:00:00:00:0a", name: "eno1" }],
  problem: null,
  ssid: "",
  warnings: [],
};
const ON: FleetRouterView = { ...OFF, enabled: true, passphrase_set: true, ssid: "Field" };

describe("the fleet router form", () => {
  it("sends only what changed", () => {
    expect(routerUpdate(ON, {})).toBeNull();
    expect(routerUpdate(ON, { enabled: true, ssid: "Field", passphrase: "", interface: "" })).toBeNull();
    expect(routerUpdate(ON, { ssid: "Field 2" })).toEqual({ ssid: "Field 2" });
    expect(routerUpdate(OFF, { enabled: true, ssid: "Field", passphrase: "synthetic-pass" })).toEqual({
      enabled: true,
      ssid: "Field",
      passphrase: "synthetic-pass",
    });
    expect(routerUpdate({ ...ON, interface: "02:00:00:00:00:0a" }, { interface: "" })).toEqual({ interface: "" });
  });

  it("asks for a name and a passphrase only where the node has none", () => {
    expect(routerFaults(OFF, {})).toEqual({ ssid: null, passphrase: null });
    expect(routerFaults(OFF, { enabled: true })).toEqual({ ssid: "missing", passphrase: "missing" });
    expect(routerFaults(ON, {})).toEqual({ ssid: null, passphrase: null });
    // An empty name would be kept as it was, so it cannot be saved.
    expect(routerFaults({ ...ON, enabled: false }, { ssid: "" }).ssid).toBe("missing");
  });

  it("counts the name in bytes and the passphrase in plain characters", () => {
    const ssid = (value: string) => routerFaults(ON, { ssid: value }).ssid;
    expect(ssid("x".repeat(32))).toBeNull();
    expect(ssid("x".repeat(33))).toBe("invalid");
    expect(ssid("ä".repeat(17))).toBe("invalid");
    expect(ssid(" Field")).toBe("invalid");
    expect(ssid("Fi\teld")).toBe("invalid");
    const passphrase = (value: string) => routerFaults(ON, { passphrase: value }).passphrase;
    expect(passphrase("x".repeat(7))).toBe("invalid");
    expect(passphrase("x".repeat(8))).toBeNull();
    expect(passphrase("x".repeat(63))).toBeNull();
    expect(passphrase("x".repeat(64))).toBe("invalid");
    expect(passphrase("pässword")).toBe("invalid");
    expect(passphrase("password ")).toBe("invalid");
  });

  it("offers a port only with several, or when the saved one is gone", () => {
    expect(choosesPort(ON)).toBe(false);
    expect(choosesPort({ ...ON, interface: "02:00:00:00:00:0a" })).toBe(false);
    expect(choosesPort({ ...ON, interface: "02:00:00:00:00:0f" })).toBe(true);
    expect(choosesPort({ ...ON, ports: [...ON.ports, { addr: null, mac: "02:00:00:00:00:0b", name: "eno2" }] })).toBe(true);
  });
});
