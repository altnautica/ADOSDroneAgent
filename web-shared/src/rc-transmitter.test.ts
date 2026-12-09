// Every rc-golden.json case against the shared RC transmitter rules. Mission
// Control runs the same file against its byte copy; Rust and Kotlin run their
// ports against it too.
import { describe, expect, it } from "vitest";

import golden from "./cockpit-spec/rc-golden.json";
import spec from "./cockpit-spec/rc-transmitter.json";
import {
  RC_CHANNEL_ORDERS,
  RC_CHANNELS,
  RcSwitches,
  channelsFromGamepad,
  isRcTransmitterGamepadId,
  rcAxes,
  validateRcSettings,
  type RcSettings,
  type RcSpec,
} from "./rc-transmitter";

const SPEC = spec as RcSpec;

describe("rc-golden axes", () => {
  for (const c of golden.axes_cases) {
    it(c.name, () => {
      const ch = [...c.channels, ...new Array<number>(RC_CHANNELS - c.channels.length).fill(-1)];
      const out = rcAxes(ch, c.settings as RcSettings, golden.conditioning);
      out.forEach((v, i) => expect(Math.abs(v - c.out[i])).toBeLessThanOrEqual(golden.tolerance));
    });
  }
});

describe("rc-golden switches", () => {
  for (const c of golden.switch_cases) {
    it(c.name, () => {
      const sw = new RcSwitches();
      const ch = new Array<number>(RC_CHANNELS).fill(-1);
      for (const step of c.steps) {
        for (const [n, v] of Object.entries(step.channels)) ch[Number(n) - 1] = v;
        const t = sw.tick(
          ch,
          step.thr,
          c.settings as RcSettings,
          golden.conditioning,
          golden.kill_hold_ms,
          step.t_ms,
        );
        expect({ t: step.t_ms, ...t }).toEqual({
          t: step.t_ms,
          actions: step.expect,
          arm_block: step.arm_block,
        });
      }
    });
  }
});

describe("rc-golden settings", () => {
  for (const c of golden.settings_cases) {
    it(c.error ?? `valid ${c.settings.channel_order}`, () => {
      const r = validateRcSettings(c.settings, SPEC);
      expect(r.ok ? null : r.error).toBe(c.error);
    });
  }
});

describe("rc transmitter identity and channels", () => {
  it("recognises the radio by the browser's id forms", () => {
    expect(isRcTransmitterGamepadId("EdgeTX Joystick (Vendor: 1209 Product: 4f54)", SPEC)).toBe(true);
    expect(isRcTransmitterGamepadId("1209-4f54-OpenTX Joystick", SPEC)).toBe(true);
    expect(
      isRcTransmitterGamepadId("Wireless Controller (STANDARD GAMEPAD Vendor: 054c Product: 09cc)", SPEC),
    ).toBe(false);
  });

  it("maps axes to CH1..CH8 and buttons to CH9 onward", () => {
    const ch = channelsFromGamepad([0.5, -2, 0, 0, 0, 0], [{ pressed: true }, { pressed: false }], SPEC);
    expect(ch.slice(0, 8)).toEqual([0.5, -1, 0, 0, 0, 0, 0, 0]);
    expect(ch.slice(8, 11)).toEqual([1, -1, -1]);
    expect(ch).toHaveLength(RC_CHANNELS);
  });

  it("lists every channel order once, the common two first", () => {
    expect(RC_CHANNEL_ORDERS.slice(0, 2)).toEqual(["AETR", "TAER"]);
    expect(new Set(RC_CHANNEL_ORDERS).size).toBe(24);
  });
});
