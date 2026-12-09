// An RC transmitter streams the axes its RC settings give and no buttons.

import { describe, expect, it } from "vitest";

import { padStreamInput } from "@/hooks/use-pilot-input";
import { RC_COND, RC_DEFAULTS, rcAxes } from "@/lib/pad/rc";
import type { PadSample } from "@/stores/input-store";

describe("pilot stream from an RC transmitter", () => {
  it("streams rcAxes for a TAER radio with buttons 0", () => {
    const channels: number[] = Array.from({ length: 32 }, (_, i) => (i < 8 ? 0 : 1));
    channels.splice(0, 4, 0.3, 0.2, -0.4, 0.6);
    const pad: PadSample = {
      index: 0,
      id: "EdgeTX Joystick",
      name: "EdgeTX Joystick",
      kind: "generic",
      standard: false,
      rc: true,
      channels,
      axes: channels.slice(0, 8),
      sticks: { l: [0.5, 0.5], r: [0.5, 0.5] },
      pressed: [true, true, true],
      values: [1, 1, 1],
      l2: 0,
      r2: 0,
      timestamp: 0,
      polledAt: 0,
    };
    const rc = { ...RC_DEFAULTS, channel_order: "TAER" };
    const out = padStreamInput(pad, { rc, stickMode: "mode2" });
    expect(out.connected).toBe(true);
    expect(out.buttons).toBe(0);
    expect(out.axes).toEqual(rcAxes(channels, rc, RC_COND));
    expect(out.axes[0]).toBeCloseTo(0.183673, 4);
    expect(out.axes[2]).toBeCloseTo(0.222222, 4);
  });
});
