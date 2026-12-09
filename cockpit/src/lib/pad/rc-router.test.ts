// An RC transmitter through the real pad router: its arm switch fires the arm
// action once on the off-to-on edge on the Feed, never off the Feed or where
// the station's native input already flies it, and its button channels never
// reach the DS4 gestures, the menu commands or the hold buttons.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { PadRouter, type PadRoute } from "@/hooks/pad-router";
import { onGamepadButtons } from "@/lib/gamepad-bus";
import type { EngineContext } from "@/lib/pad/gesture-engine";
import { RC_DEFAULTS } from "@/lib/pad/rc";
import type { NavCommand } from "@/nav/navigator";
import { useControlsStore } from "@/stores/controls-store";
import { useInputStore, type PadSample } from "@/stores/input-store";

const ran = vi.hoisted(() => [] as [string, string][]);
vi.mock("@/lib/cockpit-actions", () => ({
  runCockpitAction: (id: string, phase: string) => {
    ran.push([id, phase]);
    return true;
  },
}));

let ctx: EngineContext;

/** A radio sample: CH1..CH8 from `axes` (centred by default), CH9.. from `pressed`. */
function radio(overrides: Record<number, number>, pressed: boolean[] = []): PadSample {
  const channels: number[] = Array.from({ length: 32 }, (_, i) => (i < 8 ? 0 : -1));
  pressed.forEach((p, j) => (channels[8 + j] = p ? 1 : -1));
  for (const [n, v] of Object.entries(overrides)) channels[Number(n) - 1] = v;
  return {
    index: 0,
    id: "EdgeTX Joystick (Vendor: 1209 Product: 4f54)",
    name: "EdgeTX Joystick",
    kind: "generic",
    standard: false,
    rc: true,
    channels,
    axes: channels.slice(0, 8),
    sticks: { l: [0, 0], r: [0, 0] },
    pressed,
    values: pressed.map((p) => (p ? 1 : 0)),
    l2: 0,
    r2: 0,
    timestamp: 0,
    polledAt: 0,
  };
}

let commands: NavCommand[];
let route: PadRoute;
let router: PadRouter;
let published: boolean[][];
let offButtons: () => void = () => {};

beforeEach(() => {
  ran.length = 0;
  commands = [];
  route = "flight";
  ctx = { pickerOpen: false, landed: true, rthActive: false, vehicleVtol: false, nativeSafety: false };
  published = [];
  offButtons = onGamepadButtons((pressed) => published.push([...pressed]));
  useControlsStore.setState({ rc: RC_DEFAULTS, rcArmBlock: null });
  useInputStore.setState({ capture: false, holds: [], pad: null });
  router = new PadRouter(useControlsStore.getState().bindings, {
    command: (c) => commands.push(c),
    route: () => route,
    context: () => ctx,
    pad: () => null,
  });
});

afterEach(() => offButtons());

describe("RC transmitter through the pad router", () => {
  it("arms once when CH5 goes from off to on with the throttle centred", () => {
    router.step(radio({ 5: -1 }), 0);
    router.step(radio({ 5: 1 }), 20);
    router.step(radio({ 5: 1 }), 40);
    expect(ran).toEqual([["arm", "hold"]]);
    expect(useControlsStore.getState().rcArmBlock).toBeNull();
  });

  it("fires no DS4 gesture, menu command or hold-button press for a pressed button channel", () => {
    const cross = [true, ...Array.from({ length: 16 }, () => false)];
    for (let t = 0; t <= 2000; t += 20) router.step(radio({}, t === 0 ? [] : cross), t);
    expect(ran).toEqual([]);
    expect(commands).toEqual([]);
    expect(published.length).toBeGreaterThan(0);
    expect(published.every((p) => p.length === 0)).toBe(true);
  });

  it("fires nothing where the station's native input flies the radio", () => {
    ctx = { ...ctx, nativeSafety: true };
    router.step(radio({ 5: -1 }), 0);
    router.step(radio({ 5: 1 }), 20);
    expect(ran).toEqual([]);
  });

  it("fires nothing off the Feed, and back on the Feed an arm switch left on stays blocked", () => {
    route = "nav";
    router.step(radio({ 5: -1 }), 0);
    router.step(radio({ 5: 1 }), 20);
    expect(ran).toEqual([]);
    expect(useControlsStore.getState().rcArmBlock).toBe("arm_switch_on_at_connect");
    route = "flight";
    router.step(radio({ 5: 1 }), 40);
    router.step(radio({ 5: 1 }), 60);
    expect(ran).toEqual([]);
    expect(useControlsStore.getState().rcArmBlock).toBe("arm_switch_on_at_connect");
    router.step(radio({ 5: -1 }), 80);
    router.step(radio({ 5: 1 }), 100);
    expect(ran).toEqual([
      ["disarm", "hold"],
      ["arm", "hold"],
    ]);
  });
});
