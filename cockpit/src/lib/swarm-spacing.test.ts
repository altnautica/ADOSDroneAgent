import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import { flattenConfigSchema, stepperRange } from "@ados/web-shared/config-schema.ts";
import { SWARM_KEYS } from "@ados/web-shared/settings/swarm.ts";

describe("swarm settings", () => {
  it("refuses a zero spacing (the schema floor the stepper walks from)", () => {
    const schema = flattenConfigSchema(
      JSON.parse(readFileSync(path.resolve(__dirname, "../../../schemas/agent-config.schema.json"), "utf8")),
    );
    expect(stepperRange(schema, SWARM_KEYS.spacing)?.min).toBeGreaterThan(0);
  });

  it("asks before turning the swarm runtime on and drops the config-only claim", () => {
    const src = readFileSync(path.resolve(__dirname, "../components/settings/sections/swarm-section.tsx"), "utf8");
    expect(src).toContain("SlideConfirmDialog");
    expect(src).not.toContain("configOnlyBadge");
  });
});
