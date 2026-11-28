import path from "node:path";
import { defineConfig } from "vitest/config";

// Unit tests for the cockpit's pure logic (the detection-batch decoder, the
// overlay box-scaling math, the skill gating), plus the shared web code's own
// suites. These are DOM-free pure functions, so the node environment is enough
// — no jsdom. The @ alias mirrors the app.
//
// web-shared/src/**/*.test.ts runs here too: the shared web code is the
// @ados/web-shared workspace package, consumed as source, so its suites run
// against the same resolved dependencies as the app.
export default defineConfig({
  resolve: {
    alias: { "@": path.resolve(__dirname, "./src") },
    dedupe: ["react", "react-i18next", "i18next", "zod"],
  },
  test: {
    environment: "node",
    dir: path.resolve(__dirname, ".."),
    include: ["cockpit/src/**/*.test.ts", "web-shared/src/**/*.test.ts"],
  },
});
