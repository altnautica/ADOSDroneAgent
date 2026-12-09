// Settings › Controls for an EdgeTX/OpenTX radio in USB Joystick mode: the
// channel order, per-function reverse, the switch channels, a live channel
// monitor and why the arm switch is refused. Each change applies at once
// through `setRc` (and, on a ground-station kiosk, goes to the station).

import { useState } from "react";

import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { RC_CHANNEL_ORDERS, RC_DEFAULTS, RC_SPEC, type RcFunction, type RcSettings } from "@/lib/pad/rc";
import { useControlsStore } from "@/stores/controls-store";
import { useInputStore } from "@/stores/input-store";

const FUNCTIONS: readonly RcFunction[] = ["A", "E", "T", "R"];
const SWITCHES = ["arm_channel", "kill_channel", "rth_channel", "pause_channel"] as const;
type SwitchKey = (typeof SWITCHES)[number];
const SWITCH_CHANNELS = Array.from(
  { length: RC_SPEC.switch_channel_max - RC_SPEC.switch_channel_min + 1 },
  (_, i) => RC_SPEC.switch_channel_min + i,
);
const MONITORED = 8;

function ChannelBar({ n, v }: { n: number; v: number }) {
  const pct = Math.round(((Math.max(-1, Math.min(1, v)) + 1) / 2) * 100);
  return (
    <div className="flex items-center gap-[0.4rem] text-[0.75rem]">
      <span className="w-[3rem] text-muted-foreground">{specText("controls.rc.channel", { n })}</span>
      <div className="relative h-[0.5rem] flex-1 rounded bg-border" role="meter" aria-valuemin={-100} aria-valuemax={100} aria-valuenow={pct * 2 - 100}>
        <div className="absolute inset-y-0 left-0 rounded bg-primary" style={{ width: `${pct}%` }} />
      </div>
      <span className="w-[2.5rem] text-right tabular-nums">{Math.round(v * 100)}</span>
    </div>
  );
}

export function RcTransmitterCard() {
  const rc = useControlsStore((s) => s.rc);
  const setRc = useControlsStore((s) => s.setRc);
  const localBlock = useControlsStore((s) => s.rcArmBlock);
  const stationBlock = useControlsStore((s) => (s.stationKiosk ? (s.groundInput?.rcArmBlock ?? null) : null));
  const channels = useInputStore((s) => s.pad?.channels ?? null);
  const [error, setError] = useState<string | null>(null);
  const block = localBlock ?? stationBlock;

  const apply = (next: RcSettings) => setError(setRc(next));
  const toggleReverse = (f: RcFunction, on: boolean) =>
    apply({ ...rc, reverse: on ? [...rc.reverse.filter((x) => x !== f), f] : rc.reverse.filter((x) => x !== f) });
  const setSwitch = (key: SwitchKey, value: string) => apply({ ...rc, [key]: value === "" ? null : Number(value) });
  const isOn = (n: number | null) => n !== null && channels !== null && (channels[n - 1] ?? -1) > RC_SPEC.conditioning.switch_on_above;

  return (
    <section className="flex flex-col gap-[0.6rem] rounded-xl border border-border p-[0.6rem]" data-testid="rc-transmitter-card">
      <h3 className="text-[0.85rem] font-semibold">{specText("controls.rc.title")}</h3>
      <p className="text-[0.8rem] text-muted-foreground">{specText("controls.rc.hint")}</p>
      <label className="flex items-center gap-[0.6rem] text-[0.85rem]">
        {specText("controls.rc.channel_order")}
        <select
          value={rc.channel_order}
          onChange={(e) => apply({ ...rc, channel_order: e.target.value })}
          className="min-h-[44px] rounded-lg border border-border bg-surface px-[0.4rem]"
        >
          {RC_CHANNEL_ORDERS.map((o) => (
            <option key={o} value={o}>
              {o}
            </option>
          ))}
        </select>
      </label>
      <fieldset className="flex flex-wrap gap-[0.8rem] text-[0.85rem]">
        <legend className="pb-[0.2rem] text-muted-foreground">{specText("controls.rc.reverse")}</legend>
        {FUNCTIONS.map((f) => (
          <label key={f} className="flex min-h-[44px] items-center gap-[0.3rem]">
            <input type="checkbox" checked={rc.reverse.includes(f)} onChange={(e) => toggleReverse(f, e.target.checked)} />
            {specText(`controls.rc.fn.${f}`)}
          </label>
        ))}
      </fieldset>
      <div className="grid gap-[0.4rem] text-[0.85rem] sm:grid-cols-2">
        {SWITCHES.map((key) => (
          <label key={key} className="flex items-center justify-between gap-[0.6rem]">
            <span>
              {specText(`controls.rc.${key}`)}
              {isOn(rc[key]) ? <span className="ml-[0.3rem] text-ok">●</span> : null}
            </span>
            <select
              aria-label={specText(`controls.rc.${key}`)}
              value={rc[key] ?? ""}
              onChange={(e) => setSwitch(key, e.target.value)}
              className="min-h-[44px] rounded-lg border border-border bg-surface px-[0.4rem]"
            >
              <option value="">{specText("controls.rc.channel_off")}</option>
              {SWITCH_CHANNELS.map((n) => (
                <option key={n} value={n}>
                  {specText("controls.rc.channel", { n })}
                </option>
              ))}
            </select>
          </label>
        ))}
      </div>
      {channels ? (
        <div className="flex flex-col gap-[0.2rem]" data-testid="rc-monitor">
          <h4 className="text-[0.75rem] font-semibold uppercase tracking-wide text-muted-foreground">{specText("controls.rc.monitor")}</h4>
          {channels.slice(0, MONITORED).map((v, i) => (
            <ChannelBar key={i} n={i + 1} v={v} />
          ))}
        </div>
      ) : null}
      {block ? (
        <p role="status" className="text-[0.85rem] text-warn">
          {specText(`controls.rc.blocked.${block}`)}
        </p>
      ) : null}
      {error ? (
        <p role="alert" className="text-[0.85rem] text-err">
          {specText("controls.rc.invalid", { error })}
        </p>
      ) : null}
      <div>
        <button type="button" onClick={() => apply(RC_DEFAULTS)} className="min-h-[48px] rounded-lg border border-border px-[0.8rem] text-[0.85rem]">
          {specText("controls.rc.reset")}
        </button>
      </div>
    </section>
  );
}
