// @vitest-environment happy-dom
import { readFileSync } from "node:fs";
import path from "node:path";
import { createElement, type ReactElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { PathRow } from "@/components/settings/settings-rows";
import { ConsoleScaffold } from "@/components/ui/console-scaffold";
import { SwitchSettingRow } from "@/components/ui/setting-row";
import { curatedGroups } from "@/lib/settings-schema";
import type { AgentConfig } from "@/lib/types";
import { flattenConfigSchema } from "@ados/web-shared/config-schema.ts";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const body = readFileSync(path.resolve(__dirname, "../../../../schemas/agent-config.schema.json"), "utf8");
const schema = flattenConfigSchema(JSON.parse(body));
const noop = () => {};

let host: HTMLDivElement;
let root: Root;
const show = (el: ReactElement) => act(async () => root.render(el));

beforeEach(() => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response(body, { headers: { "content-type": "application/json" } })));
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

describe("a switch in the list of all settings", () => {
  const config = { network: { mac_pin: { apply_live_allowed: false, enabled: false } } } as unknown as AgentConfig;
  const row = (leaf: string, write: () => Promise<{ ok: boolean; error?: string }>) =>
    createElement(PathRow, { path: `network.mac_pin.${leaf}`, config, schema, onDrill: noop, onEdit: noop, write });

  it("asks before a risky one is written, and writes nothing when the answer is no", async () => {
    const write = vi.fn(async () => ({ ok: true }));
    await show(row("apply_live_allowed", write));
    await act(async () => host.querySelector<HTMLButtonElement>('[role="switch"]')!.click());
    const dialog = document.querySelector('[role="dialog"],[role="alertdialog"]')!;
    expect(dialog).not.toBeNull();
    // The slide gets the rest of the row; without that it is too thin to drag.
    expect(dialog.querySelector('[role="slider"]')!.parentElement!.className).toContain("flex-1");
    expect(write).not.toHaveBeenCalled();
    const cancel = [...dialog.querySelectorAll("button")].find((b) => b.textContent === "Cancel")!;
    await act(async () => cancel.click());
    expect(write).not.toHaveBeenCalled();
    expect(document.querySelector('[role="dialog"],[role="alertdialog"]')).toBeNull();
  });

  it("writes an ordinary one at once and says why a refused write did not land", async () => {
    const write = vi.fn(async () => ({ ok: false, error: "disk is full" }));
    await show(row("enabled", write));
    await act(async () => host.querySelector<HTMLButtonElement>('[role="switch"]')!.click());
    expect(write).toHaveBeenCalledWith("network.mac_pin.enabled", "true");
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("disk is full");
  });
});

describe("a switch the node has not reported", () => {
  it("shows a dash and takes no press", async () => {
    const change = vi.fn();
    await show(createElement(SwitchSettingRow, { title: "Hotspot", checked: null, onChange: change }));
    const button = host.querySelector<HTMLButtonElement>('[role="switch"]')!;
    expect(host.textContent).toContain("—");
    expect(button.disabled).toBe(true);
  });
});

describe("the scroll place of a drilled page", () => {
  const page = (id: string) => createElement(ConsoleScaffold, { title: id, page: id, children: id });

  it("opens a page at its top and returns to where the last one was left", async () => {
    await show(page("root"));
    const scroller = host.querySelector<HTMLElement>(".overflow-y-auto")!;
    scroller.scrollTop = 240;
    scroller.dispatchEvent(new Event("scroll", { bubbles: true }));
    await show(page("child"));
    expect(scroller.scrollTop).toBe(0);
    await show(page("root"));
    expect(scroller.scrollTop).toBe(240);
  });
});

describe("the setting groups", () => {
  const config = {
    agent: { name: "node" },
    ground_station: { role: "direct", mesh: { channel: 6 }, display: { type: "none" } },
    ui: { theme: "dark" },
  } as unknown as AgentConfig;
  const ids = (profile: string) => curatedGroups(config, profile).map((g) => g.id);

  it("leaves out what only a ground station uses on a drone", () => {
    expect(ids("drone")).toEqual(["profile"]);
    expect(ids("ground_station")).toEqual(["profile", "mesh", "display"]);
  });
});
