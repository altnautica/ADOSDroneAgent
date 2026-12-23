import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import {
  enumOptions,
  flattenConfigSchema,
  isSecret,
  leafAt,
  needsReboot,
  numberBound,
  stepperRange,
  withinBound,
} from "./config-schema";
import en from "./locales/en.json";

// The committed schema the agent serves at /api/config/schema.
const committed = JSON.parse(
  readFileSync(path.resolve(__dirname, "../../schemas/agent-config.schema.json"), "utf8"),
) as unknown;

const fixture = {
  type: "object",
  properties: {
    mavlink: { $ref: "#/$defs/Mavlink" },
    battery: { $ref: "#/$defs/Battery" },
    api: { $ref: "#/$defs/Api" },
  },
  $defs: {
    Mavlink: {
      "x-reboot": true,
      properties: {
        source: { enum: ["auto", "serial"], default: "auto", type: "string" },
        baud_rate: { type: "integer", default: 57600 },
        endpoints: { type: "array", items: { type: "object" } },
      },
    },
    Battery: {
      properties: {
        low_cell_mv: { type: "integer", minimum: 2500, maximum: 4200, default: 3500 },
        gauge: { anyOf: [{ $ref: "#/$defs/Gauge" }, { type: "null" }], default: null },
        capacity_mah: { anyOf: [{ type: "integer", minimum: 1 }, { type: "null" }], description: "Pack size" },
      },
    },
    Gauge: { properties: { enabled: { type: "boolean", default: false } } },
    Api: { properties: { api_key: { type: "string", "x-secret": true, default: "" } } },
  },
};

describe("config schema flattening", () => {
  it("carries kinds, bounds, secrets and inherited reboot flags", () => {
    const s = flattenConfigSchema(fixture);
    expect(leafAt(s, "mavlink.source")?.kind).toEqual({ type: "enum", values: ["auto", "serial"] });
    expect(leafAt(s, "mavlink.baud_rate")?.kind).toEqual({ type: "int", min: undefined, max: undefined });
    expect(leafAt(s, "mavlink.endpoints")?.kind).toEqual({ type: "opaque" });
    expect(numberBound(s, "battery.low_cell_mv")).toEqual({ min: 2500, max: 4200, int: true });
    // A nullable object recurses into its leaves.
    expect(leafAt(s, "battery.gauge.enabled")?.kind).toEqual({ type: "bool" });
    const cap = leafAt(s, "battery.capacity_mah");
    expect(cap?.nullable).toBe(true);
    expect(cap?.kind).toEqual({ type: "int", min: 1, max: undefined });
    expect(cap?.description).toBe("Pack size");
    expect(isSecret(s, "api.api_key")).toBe(true);
    expect(isSecret(s, "mavlink.source")).toBe(false);
    // A model's x-reboot marks every leaf under it, and the group itself.
    expect(needsReboot(s, "mavlink.baud_rate")).toBe(true);
    expect(needsReboot(s, "mavlink")).toBe(true);
    expect(needsReboot(s, "battery.low_cell_mv")).toBe(false);
    expect(needsReboot(s, "battery")).toBe(false);
  });

  it("reads the committed agent schema", () => {
    const s = flattenConfigSchema(committed);
    const secrets = [...s.leaves.values()].filter((l) => l.secret).map((l) => l.key).sort();
    expect(secrets).toEqual([
      "network.hotspot.password",
      "security.api.api_key",
      "security.hmac_secret",
    ]);
    expect(numberBound(s, "ground_station.mesh.channel")).toEqual({ min: 1, max: 13, int: true });
    expect(numberBound(s, "video.wfb.mcs_index")).toEqual({ min: 0, max: 11, int: true });
    expect(enumOptions(s, "video.camera.rotation")).toEqual(["0", "90", "180", "270"]);
    expect(needsReboot(s, "video.wfb.channel")).toBe(true);
    expect(leafAt(s, "video.wfb.channel")?.restart).toEqual(["ados-wfb", "ados-wfb-rx"]);
    // A nullable setting carries its mark on the union, not on a branch.
    expect(leafAt(s, "video.profile")?.restart).toEqual(["ados-video"]);
    expect(leafAt(s, "agent.profile")?.restart).toEqual([]);
    expect(needsReboot(s, "agent.profile")).toBe(true);
    expect(needsReboot(s, "agent.name")).toBe(false);
    // Only the installer reads this one: no restart applies it.
    expect(leafAt(s, "hardware.gpio_out_enabled")).toMatchObject({ upgrade: true, reboot: false });
    expect(leafAt(s, "agent.name")?.upgrade).toBe(false);
    expect(needsReboot(s, "ui.theme")).toBe(false);
  });

  it("says what the WebSocket auth default really is", () => {
    const on = leafAt(flattenConfigSchema(committed), "mavlink.ws_proxy_enforce_auth")?.default === true;
    expect(en.settingsMore.security.wsEnforceHint).toContain(on ? "On by default" : "Off by default");
  });

  it("gives steppers and checks the schema's own range", () => {
    const s = flattenConfigSchema(committed);
    expect(stepperRange(null, "mavlink.system_id")).toBeNull();
    expect(stepperRange(s, "mavlink.system_id")).toEqual({ min: 1, max: 255 });
    expect(stepperRange(s, "vision.confidence_threshold", 100)).toEqual({ min: 5, max: 100 });
    expect(stepperRange(s, "battery.low_cell_mv", 1, { min: 3000 })).toEqual({ min: 3000, max: 4200 });
    expect(stepperRange(s, "vision.designate_hold_s")).toBeNull();
    const id = numberBound(s, "mavlink.system_id");
    expect(withinBound(id, 1)).toBe(true);
    expect(withinBound(id, 0)).toBe(false);
    expect(withinBound(id, 256)).toBe(false);
    expect(withinBound(id, 1.5)).toBe(false);
    expect(withinBound(undefined, 7)).toBe(true);
  });
});
