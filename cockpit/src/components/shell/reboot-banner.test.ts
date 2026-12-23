// @vitest-environment happy-dom
import { readFileSync } from "node:fs";
import path from "node:path";
import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { markRebootPending, useConfigStore } from "@/stores/config-store";

import { RebootBanner } from "./reboot-banner";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const schema = readFileSync(path.resolve(__dirname, "../../../../schemas/agent-config.schema.json"), "utf8");
const json = (body: unknown) => new Response(typeof body === "string" ? body : JSON.stringify(body), { headers: { "content-type": "application/json" } });

let services: string[] = [];
let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input instanceof Request ? input.url : input);
      if (url.includes("/api/config/schema")) return json(schema);
      if (url.includes("/api/services")) return json({ services: services.map((name) => ({ name })) });
      return json({});
    }),
  );
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  useConfigStore.getState().clearReboot();
  vi.unstubAllGlobals();
});

async function show(): Promise<void> {
  await act(async () => root.render(createElement(RebootBanner)));
}

const settled = (check: () => void) => act(async () => void (await vi.waitFor(check)));

describe("the pending restart banner", () => {
  it("names the service that applies the change and offers to restart it", async () => {
    services = ["ados-video", "ados-mavlink"];
    markRebootPending("video.camera.fps");
    await show();
    await settled(() => expect(host.textContent).toContain("Restart the video service to apply"));
    expect(host.textContent).toContain("Restart now");
  });

  it("offers a reboot when no single service reads a change", async () => {
    services = ["ados-video"];
    markRebootPending("video.camera.fps");
    markRebootPending("logging.level");
    await show();
    await settled(() => expect(host.textContent).toContain("Reboot companion computer"));
  });

  it("drops a change that waits for a service this node does not run", async () => {
    services = ["ados-video"];
    markRebootPending("ground_station.mesh.channel");
    await show();
    await settled(() => expect(useConfigStore.getState().pendingRebootPaths).toEqual([]));
    expect(host.textContent).toBe("");
  });

  it("clears once the service restarted, but not for a change saved after that", async () => {
    services = ["ados-video"];
    markRebootPending("video.camera.fps");
    useConfigStore.getState().serviceRestarted("ados-video");
    markRebootPending("video.camera.width");
    await show();
    await settled(() => expect(host.textContent).toContain("video service"));
    await act(async () => useConfigStore.getState().serviceRestarted("ados-video"));
    expect(host.textContent).toBe("");
  });
});
