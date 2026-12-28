// The Settings tree reads every field's secrecy and bounds from the agent's
// config schema (the committed schema the agent serves at /api/config/schema),
// not from a hand list: no `x-secret` field ever shows its redacted value, and
// the numpad offers the model's own bounds.

import { readFileSync } from "node:fs";
import path from "node:path";

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { LeafEditor } from "@/components/settings/leaf-editor";
import { PathRow } from "@/components/settings/settings-rows";
import type { AgentConfig } from "@/lib/types";
import { flattenConfigSchema, REDACTION_SENTINEL } from "@ados/web-shared/config-schema.ts";
import "@ados/web-shared/i18n.ts";

const schema = flattenConfigSchema(
  JSON.parse(readFileSync(path.resolve(__dirname, "../../../../schemas/agent-config.schema.json"), "utf8")),
);
const secrets = [...schema.leaves.values()].filter((l) => l.secret).map((l) => l.key);

/** A config dump carrying `value` at `dotpath`. */
function configWith(dotpath: string, value: unknown): AgentConfig {
  const root: Record<string, unknown> = {};
  const parts = dotpath.split(".");
  let node = root;
  for (const p of parts.slice(0, -1)) node = (node[p] = {}) as Record<string, unknown>;
  node[parts[parts.length - 1]] = value;
  return root as AgentConfig;
}

const noop = () => {};
const write = async () => ({ ok: true }) as never;

describe("schema-driven settings", () => {
  it("knows the secret fields from the schema", () => {
    expect(secrets.sort()).toEqual([
      "network.hotspot.password",
      "security.api.api_key",
      "security.hmac_secret",
    ]);
  });

  it.each(secrets)("never shows the redacted value of %s, in its row or its editor", (key) => {
    const config = configWith(key, REDACTION_SENTINEL);
    const row = renderToStaticMarkup(
      createElement(PathRow, { path: key, config, schema, onDrill: noop, onEdit: noop, write }),
    );
    expect(row).not.toContain(REDACTION_SENTINEL);
    expect(row).toContain("hidden");
    const editor = renderToStaticMarkup(createElement(LeafEditor, { path: key, config, schema, write, onDone: noop }));
    expect(editor).not.toContain(REDACTION_SENTINEL);
  });

  it("offers the mesh channel's schema bound, 1 to 13", () => {
    const config = configWith("ground_station.mesh.channel", 6);
    const editor = renderToStaticMarkup(
      createElement(LeafEditor, { path: "ground_station.mesh.channel", config, schema, write, onDone: noop }),
    );
    expect(editor).toContain("1 to 13, whole numbers");
  });

  it("offers Off for an on/off value that is not set, as a change", () => {
    const key = "vision.enabled";
    const editor = renderToStaticMarkup(
      createElement(LeafEditor, { path: key, config: configWith(key, null), schema, write, onDone: noop }),
    );
    // Neither choice is picked yet, so picking Off is a change that can be saved.
    expect(editor.match(/aria-pressed="false"/g)).toHaveLength(2);
    expect(editor).not.toContain(`aria-pressed="true"`);
    expect(editor).toContain("Unset");
  });

  it("shows the fleet router's fields and lets none of them be changed", () => {
    const keys = [...schema.leaves.keys()].filter((k) => k.startsWith("network.fleet_router."));
    expect(keys).toHaveLength(3);
    for (const key of keys) {
      const value = key.endsWith("enabled") ? true : "";
      const row = renderToStaticMarkup(
        createElement(PathRow, { path: key, config: configWith(key, value), schema, onDrill: noop, onEdit: noop, write }),
      );
      expect(row).toContain("Read-only");
      expect(row).not.toContain("<button");
      expect(row.includes("Auto-detect")).toBe(key.endsWith("interface"));
    }
  });
});
