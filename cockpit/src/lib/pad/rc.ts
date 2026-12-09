// An EdgeTX/OpenTX radio in USB Joystick mode as a cockpit controller: the
// shared channel, stick and switch logic (`web-shared/src/rc-transmitter.ts`)
// bound to the shared spec (`cockpit-spec/rc-transmitter.json`).

import spec from "@ados/web-shared/cockpit-spec/rc-transmitter.json";
import {
  isRcTransmitterGamepadId,
  type RcConditioning,
  type RcSettings,
  type RcSpec,
} from "@ados/web-shared/rc-transmitter.ts";

export {
  channelsFromGamepad,
  rcAxes,
  RC_CHANNEL_ORDERS,
  RC_CHANNELS,
  RcSwitches,
  validateRcSettings,
  type RcAction,
  type RcArmBlock,
  type RcFunction,
  type RcSettings,
  type RcTick,
} from "@ados/web-shared/rc-transmitter.ts";

export const RC_SPEC = spec as RcSpec;
export const RC_COND: RcConditioning = RC_SPEC.conditioning;
export const RC_DEFAULTS: RcSettings = RC_SPEC.defaults;

/** The browser `Gamepad.id` belongs to an RC transmitter. */
export function isRcPad(id: string): boolean {
  return isRcTransmitterGamepadId(id, RC_SPEC);
}
