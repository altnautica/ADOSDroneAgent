import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import { flattenConfigSchema } from "../config-schema";
import { restartNote, restartPlan, SERVICE_KEY } from "./restart";

const schema = flattenConfigSchema(
  JSON.parse(readFileSync(path.resolve(__dirname, "../../../schemas/agent-config.schema.json"), "utf8")),
);

describe("restart marks", () => {
  it("names the service a setting waits for", () => {
    // The vision engine captures a ribbon camera at the same settings.
    expect(restartNote(schema, "video.camera.fps")).toBe("Applies after the video and vision services restart");
    // A drone's and a ground station's radio services are one radio.
    expect(restartNote(schema, "video.wfb.band")).toBe("Applies after the radio service restarts");
    expect(restartNote(schema, "control.mode")).toBe("Applies after the MAVLink and pilot services restart");
    expect(restartNote(schema, "logging.level")).toBe("Applies after this node restarts");
    expect(restartNote(schema, "hardware.gpio_out_enabled")).toBe("Applies at the next agent install or upgrade");
    expect(restartNote(schema, "battery.low_cell_mv")).toBeNull();
    expect(restartNote(null, "video.camera.fps")).toBeNull();
  });

  it("has a word for every service the schema names", () => {
    const units = new Set([...schema.leaves.values()].flatMap((l) => l.restart));
    expect([...units].filter((u) => !Object.hasOwn(SERVICE_KEY, u))).toEqual([]);
  });
});

describe("restart plan", () => {
  const drone = ["ados-video", "ados-mavlink", "ados-wfb"];

  it("restarts only the services this node runs, once each", () => {
    expect(restartPlan(schema, ["video.camera.fps", "video.camera.width", "video.wfb.band"], drone)).toEqual({
      units: ["ados-video", "ados-wfb"],
      node: false,
    });
    expect(restartPlan(schema, ["video.camera.fps"], ["ados-video.service"]).units).toEqual(["ados-video.service"]);
  });

  it("asks for a restart of the node when no service reads the value, or the hints are unread", () => {
    expect(restartPlan(schema, ["logging.level", "video.camera.fps"], drone)).toEqual({ units: ["ados-video"], node: true });
    expect(restartPlan(null, ["video.camera.fps"], drone).node).toBe(true);
  });

  it("has nothing to do for a service of another kind of node, or a setting that applies at once", () => {
    expect(restartPlan(schema, ["ground_station.mesh.channel", "battery.low_cell_mv"], drone)).toEqual({ units: [], node: false });
    expect(restartPlan(null, [], null)).toEqual({ units: [], node: false });
  });
});
