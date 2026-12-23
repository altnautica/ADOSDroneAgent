// A skill's Tweak parameters read from the manifest: their words, units and
// the conditions they show under.

import { describe, expect, it } from "vitest";

import { parseSkillParams } from "@/lib/extensions";
import { visibleParams } from "@/lib/skill-picker-model";

const STRINGS = { "settings.mode": "Mode", "settings.strict": "Same subject only", "turn.cw": "Clockwise" };

const param = (key: string, schema: object, ui: object) => ({ key, binding: "plugin.config", schema, ui });
const params = parseSkillParams(
  [
    param("mode", { type: "string", enum: ["smart", "strict"], default: "smart" }, {
      label: "settings.mode",
      options: [
        { value: "smart", label: "Best match" },
        { value: "strict", label: "settings.strict" },
      ],
    }),
    param("turn", { type: "string", enum: ["cw", "ccw"] }, { label: "Turn" }),
    param("distance_m", { type: "number", minimum: 3, maximum: 30, default: 6 }, { label: "Distance", unit: "m" }),
    param("angle", { type: "number", minimum: 0, maximum: 360 }, {
      unit: "deg",
      visible_if: { all: [{ key: "mode", in: ["strict"] }, { key: "distance_m", min: 5, max: 10 }] },
    }),
  ],
  STRINGS,
);

describe("parseSkillParams", () => {
  it("words the choices: by option, by the plugin's strings, else as written", () => {
    expect(params.get("mode")).toMatchObject({ label: "Mode", labels: ["Best match", "Same subject only"] });
    expect(params.get("turn")).toMatchObject({ labels: ["Clockwise", "ccw"] });
  });

  it("carries the unit as shown", () => {
    expect(params.get("distance_m")).toMatchObject({ unit: " m" });
    expect(params.get("angle")).toMatchObject({ unit: "°" });
  });
});

describe("visibleParams", () => {
  const shown = (values: Record<string, string | number | null>) =>
    visibleParams([...params.values()], values).some((p) => p.key === "angle");

  it("applies every test of a condition", () => {
    expect(shown({ mode: "strict", distance_m: 6 })).toBe(true);
    expect(shown({ mode: "smart", distance_m: 6 })).toBe(false);
    expect(shown({ mode: "strict", distance_m: 12 })).toBe(false);
    expect(shown({ mode: "strict", distance_m: null })).toBe(false);
  });
});
