import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import { flattenConfigSchema } from "../config-schema";
import { askFirst } from "./ask-first";

const schema = flattenConfigSchema(
  JSON.parse(readFileSync(path.resolve(__dirname, "../../../schemas/agent-config.schema.json"), "utf8")),
);

describe("questions before a risky write", () => {
  it("asks before a band change and before addresses may change on a live interface", () => {
    expect(askFirst("video.wfb.band", "all")?.action).toBe("Change band");
    expect(askFirst("network.mac_pin.apply_live_allowed", true)).not.toBeNull();
    expect(askFirst("network.mac_pin.apply_live_allowed", false)).toBeNull();
  });

  it("asks both ways where either answer changes who can reach the node", () => {
    for (const key of ["mavlink.ws_proxy_enforce_auth", "security.hmac_enabled", "security.setup_token_required"]) {
      const on = askFirst(key, "true");
      const off = askFirst(key, "false");
      expect(on?.title, key).toBeTruthy();
      expect(off?.title, key).toBeTruthy();
      expect(on?.title).not.toBe(off?.title);
    }
  });

  it("names the chosen link when the flight controller connection changes", () => {
    expect(askFirst("mavlink.source", "udp")?.body).toContain("UDP");
  });

  it("asks before a swarm mode that moves the aircraft, and holds without asking", () => {
    for (const mode of ["flocking", "formation"]) expect(askFirst("swarm.mode", mode)?.action, mode).toBe("Change mode");
    expect(askFirst("swarm.mode", "hold")).toBeNull();
  });

  it("asks nothing for an ordinary setting", () => {
    expect(askFirst("video.camera.hflip", true)).toBeNull();
    expect(askFirst("battery.low_cell_mv", 3400)).toBeNull();
  });

  it("asks only about keys the agent has", () => {
    for (const key of [
      "video.wfb.fleet_id", "video.wfb.band", "mavlink.source", "swarm.separation.radius_m", "swarm.separation.hard_m", "agent.profile",
      "ground_station.role", "swarm.enabled", "swarm.mode", "network.mac_pin.apply_live_allowed", "video.usb_recovery.allow_ppps", "mavlink.ws_proxy_enforce_auth",
      "security.hmac_enabled", "security.setup_token_required", "mcp.token_accept_enabled", "ground_station.kiosk.enabled",
      "discovery.mdns_enabled", "network.hotspot.enabled",
    ]) {
      expect(schema.leaves.has(key), key).toBe(true);
      expect(askFirst(key, true) ?? askFirst(key, false), key).not.toBeNull();
    }
  });
});
