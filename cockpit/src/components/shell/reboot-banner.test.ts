import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import { flattenConfigSchema } from "@ados/web-shared/config-schema.ts";

import { videoRestartApplies } from "@/lib/reboot-scope";

const schema = flattenConfigSchema(
  JSON.parse(readFileSync(path.resolve(__dirname, "../../../../schemas/agent-config.schema.json"), "utf8")),
);

describe("the pending-reboot banner", () => {
  it("offers a video restart only when that alone applies every pending change", () => {
    expect(videoRestartApplies(schema, ["video.camera.fps", "video.camera.bitrate_kbps"])).toBe(true);
    // The radio reads its own block, though it sits under `video`.
    expect(videoRestartApplies(schema, ["video.camera.fps", "video.wfb.band"])).toBe(false);
    expect(videoRestartApplies(schema, ["video.camera.fps", "network.hotspot.ssid"])).toBe(false);
    expect(videoRestartApplies(null, ["video.camera.fps"])).toBe(false);
    expect(videoRestartApplies(schema, [])).toBe(false);
  });

  it("reports a failed reboot request instead of swallowing it", () => {
    const src = readFileSync(path.resolve(__dirname, "reboot-banner.tsx"), "utf8");
    expect(src).toContain("toastFromError(err, t(\"diagnostics.reboot.failed\"))");
    expect(src).not.toMatch(/catch \{\s*\/\//);
  });
});
