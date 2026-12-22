import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import strings from "../cockpit-spec/setup-strings.json";

const S: Record<string, string> = strings.strings;
const SETUP_DIR = path.resolve(__dirname, "../../../crates/ados-pilot/src/setup");

/** Every literal error code the pilot's setup handler answers with. */
function pilotSetupErrors(): string[] {
  const src = readdirSync(SETUP_DIR)
    .filter((f) => f.endsWith(".rs") && !f.includes("test"))
    .map((f) => readFileSync(path.join(SETUP_DIR, f), "utf8"))
    .join("\n");
  return [...new Set([...src.matchAll(/reply_err\("([a-z_]+)"\)/g)].map((m) => m[1]))].sort();
}

describe("setup error words", () => {
  it("finds the pilot's setup error codes", () => {
    expect(pilotSetupErrors()).toContain("not_running");
  });

  it("word every setup error code the pilot can answer with", () => {
    const missing = pilotSetupErrors().filter((code) => !S[`setup.err.${code}`]);
    expect(missing).toEqual([]);
  });

  it("say the onboard pilot is not running for `not_running`", () => {
    expect(S["setup.err.not_running"]).toBe("The onboard pilot is not running");
  });
});
