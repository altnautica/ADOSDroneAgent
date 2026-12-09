// An EdgeTX/OpenTX radio in USB Joystick (Classic) mode as an ADOS controller:
// its channels, stick conditioning and switch actions. The rules are
// cockpit-spec/rc-transmitter.json's, tested against cockpit-spec/rc-golden.json
// by every port (Rust, this file, Kotlin).
//
// No imports: Mission Control carries this file as a byte copy, so every
// function takes the spec values it needs as parameters.

export type RcFunction = "A" | "E" | "T" | "R";

export interface RcSettings {
  channel_order: string;
  reverse: RcFunction[];
  arm_channel: number | null;
  kill_channel: number | null;
  rth_channel: number | null;
  pause_channel: number | null;
}

export interface RcConditioning {
  stick_deadband: number;
  throttle_deadband: number;
  switch_on_above: number;
}

export interface RcSpec {
  v: number;
  identity: { usb_vendor: number; usb_product: number; web_id_pattern: string; name_pattern: string };
  channels: {
    linux_evdev: { axes: number[]; buttons: number[] };
    web: { axes: number[]; buttons_first: number; buttons_count: number };
    android: { axes: string[]; buttons: string[] };
  };
  conditioning: RcConditioning;
  switch_channel_min: number;
  switch_channel_max: number;
  defaults: RcSettings;
}

export const RC_CHANNELS = 32;

const FUNCTIONS: readonly RcFunction[] = ["A", "E", "T", "R"];

function permutations(items: readonly string[]): string[] {
  if (items.length <= 1) return [items.join("")];
  const out: string[] = [];
  items.forEach((head, i) => {
    const rest = [...items.slice(0, i), ...items.slice(i + 1)];
    for (const tail of permutations(rest)) out.push(head + tail);
  });
  return out;
}

/** Every order of the four stick functions on CH1..CH4, the common two first. */
export const RC_CHANNEL_ORDERS: readonly string[] = [
  "AETR",
  "TAER",
  ...permutations(FUNCTIONS)
    .filter((o) => o !== "AETR" && o !== "TAER")
    .sort(),
];

/** Whether a browser Gamepad id names an EdgeTX/OpenTX radio. */
export function isRcTransmitterGamepadId(id: string, spec: RcSpec): boolean {
  return (
    new RegExp(spec.identity.web_id_pattern, "i").test(id) ||
    new RegExp(spec.identity.name_pattern, "i").test(id)
  );
}

/** CH1..CH32 from a browser Gamepad's axes and buttons. */
export function channelsFromGamepad(
  axes: readonly number[],
  buttons: readonly { pressed: boolean }[],
  spec: RcSpec,
): number[] {
  const ch = new Array<number>(RC_CHANNELS).fill(-1);
  spec.channels.web.axes.forEach((axis, i) => {
    const v = axes[axis];
    ch[i] = typeof v === "number" && Number.isFinite(v) ? Math.max(-1, Math.min(1, v)) : 0;
  });
  const first = spec.channels.web.axes.length;
  for (let j = 0; j < spec.channels.web.buttons_count && first + j < RC_CHANNELS; j++) {
    const b = buttons[spec.channels.web.buttons_first + j];
    ch[first + j] = b?.pressed ? 1 : -1;
  }
  return ch;
}

const SWITCH_FIELDS = ["arm_channel", "kill_channel", "rth_channel", "pause_channel"] as const;

export function validateRcSettings(
  v: unknown,
  spec: RcSpec,
): { ok: true; settings: RcSettings } | { ok: false; error: string } {
  const o = (typeof v === "object" && v !== null ? v : {}) as Record<string, unknown>;
  const order = o.channel_order;
  if (
    typeof order !== "string" ||
    order.length !== 4 ||
    [...order].sort().join("") !== [...FUNCTIONS].sort().join("")
  ) {
    return { ok: false, error: "channel_order must be a permutation of AETR" };
  }
  const reverse = o.reverse ?? [];
  if (
    !Array.isArray(reverse) ||
    reverse.some((f) => !FUNCTIONS.includes(f as RcFunction)) ||
    new Set(reverse).size !== reverse.length
  ) {
    return { ok: false, error: "reverse must list distinct functions from AETR" };
  }
  const channels: Record<(typeof SWITCH_FIELDS)[number], number | null> = {
    arm_channel: null,
    kill_channel: null,
    rth_channel: null,
    pause_channel: null,
  };
  for (const field of SWITCH_FIELDS) {
    const c = o[field] ?? null;
    if (
      c !== null &&
      !(
        typeof c === "number" &&
        Number.isInteger(c) &&
        c >= spec.switch_channel_min &&
        c <= spec.switch_channel_max
      )
    ) {
      return {
        ok: false,
        error: `${field} must be null or ${spec.switch_channel_min}..${spec.switch_channel_max}`,
      };
    }
    channels[field] = c;
  }
  const used = SWITCH_FIELDS.map((f) => channels[f]).filter((c): c is number => c !== null);
  if (new Set(used).size !== used.length) {
    return { ok: false, error: "switch channels must differ" };
  }
  return {
    ok: true,
    settings: { channel_order: order, reverse: reverse as RcFunction[], ...channels },
  };
}

function deadband(v: number, d: number): number {
  const a = Math.abs(v);
  if (a <= d) return 0;
  return Math.max(-1, Math.min(1, (Math.sign(v) * (a - d)) / (1 - d)));
}

/** `[roll, pitch, thr, yaw]` from the channels: + right, forward, climb, clockwise. */
export function rcAxes(
  ch: readonly number[],
  s: RcSettings,
  c: RcConditioning,
): [number, number, number, number] {
  const one = (f: RcFunction): number => {
    const raw = ch[s.channel_order.indexOf(f)] ?? 0;
    const v = s.reverse.includes(f) ? -raw : raw;
    return deadband(v, f === "T" ? c.throttle_deadband : c.stick_deadband);
  };
  return [one("A"), one("E"), one("T"), one("R")];
}

export interface RcAction {
  name: "arm" | "disarm" | "kill" | "rth" | "pause";
  held_ms: number;
}

export type RcArmBlock = "arm_switch_on_at_connect" | "throttle_not_centred";

export interface RcTick {
  actions: RcAction[];
  arm_block: RcArmBlock | null;
}

interface SwitchState {
  arm: boolean;
  kill: boolean;
  rth: boolean;
  pause: boolean;
}

/** Edge-triggered switch actions. A settings change or a pad reopen calls reset(). */
export class RcSwitches {
  private prev: SwitchState | null = null;
  private armBlock: RcArmBlock | null = null;
  private killOnAt: number | null = null;
  private killFired = false;

  reset(): void {
    this.prev = null;
    this.armBlock = null;
    this.killOnAt = null;
    this.killFired = false;
  }

  tick(
    ch: readonly number[],
    thr: number,
    s: RcSettings,
    c: RcConditioning,
    killHoldMs: number,
    nowMs: number,
  ): RcTick {
    const on = (n: number | null): boolean =>
      n !== null && (ch[n - 1] ?? -1) > c.switch_on_above;
    const cur: SwitchState = {
      arm: on(s.arm_channel),
      kill: on(s.kill_channel),
      rth: on(s.rth_channel),
      pause: on(s.pause_channel),
    };
    const actions: RcAction[] = [];
    const prev = this.prev;
    this.prev = cur;
    if (prev === null) {
      if (cur.arm) this.armBlock = "arm_switch_on_at_connect";
      return { actions, arm_block: this.armBlock };
    }

    if (cur.kill) {
      if (!prev.kill) {
        this.killOnAt = nowMs;
        this.killFired = false;
      }
      if (this.killOnAt !== null && !this.killFired && nowMs - this.killOnAt >= killHoldMs) {
        actions.push({ name: "kill", held_ms: nowMs - this.killOnAt });
        this.killFired = true;
      }
    } else {
      this.killOnAt = null;
      this.killFired = false;
    }

    if (prev.arm && !cur.arm) {
      actions.push({ name: "disarm", held_ms: 0 });
      this.armBlock = null;
    }
    if (!prev.arm && cur.arm && this.armBlock !== "arm_switch_on_at_connect") {
      if (thr === 0) {
        actions.push({ name: "arm", held_ms: 0 });
        this.armBlock = null;
      } else {
        this.armBlock = "throttle_not_centred";
      }
    }

    if (!prev.rth && cur.rth) actions.push({ name: "rth", held_ms: 0 });
    if (prev.rth && !cur.rth) actions.push({ name: "pause", held_ms: 0 });
    if (!prev.pause && cur.pause) actions.push({ name: "pause", held_ms: 0 });

    return { actions, arm_block: this.armBlock };
  }
}
