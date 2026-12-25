// The swarm this node is in and the last stop sent from this cockpit. Every
// request goes out at once and its result stays with its slot; the verdict per
// slot is the shared `slotStopVerdict`.

import { create } from "zustand";

import { slotStopVerdict, type SlotStopVerdict, type StopSend } from "@ados/web-shared/hud/swarm-stop.ts";
import {
  flightCommand,
  getSwarmView,
  postSwarm,
  slotBase,
  swarmFailure,
  type SwarmSlot,
  type SwarmView,
} from "@/lib/swarm-stop";

export interface SwarmStopRun {
  sentAt: number;
  slots: readonly SwarmSlot[];
  latch: Readonly<Record<number, StopSend>>;
  pause: Readonly<Record<number, StopSend>>;
  /** The epoch this node gave the stop. */
  epoch: number | null;
  /** Whether this node's radio sent it to the fleet; null until it answers. */
  onAir: boolean | null;
}

export interface SwarmResumeResult {
  /** Why the stop is still in force, or null once it is cleared. */
  failure: string | null;
  handedBack: number;
  refused: { slot: number; reason: string | null }[];
}

interface SwarmStopStore {
  view: SwarmView | null;
  /** When `view` was read. */
  readAt: number;
  run: SwarmStopRun | null;
  refresh: (signal?: AbortSignal) => Promise<void>;
  stop: (groundStation: boolean) => Promise<void>;
  resume: (groundStation: boolean) => Promise<SwarmResumeResult>;
}

export const useSwarmStopStore = create<SwarmStopStore>((set, get) => ({
  view: null,
  readAt: 0,
  run: null,

  async refresh(signal) {
    // A failed read keeps the last one, whose readings age out on their own.
    const view = await getSwarmView(signal);
    set({ view, readAt: Date.now() });
  },

  async stop(groundStation) {
    const slots = get().view?.slots ?? [];
    const bases = new Map(slots.map((s) => [s.slot, slotBase(s, groundStation)]));
    const sends = () => Object.fromEntries(slots.map((s) => [s.slot, { state: bases.get(s.slot) == null ? "none" : "sending" } as StopSend]));
    let latest: SwarmStopRun = { sentAt: Date.now(), slots, latch: sends(), pause: sends(), epoch: null, onAir: null };
    set({ run: latest });
    // A newer press owns the store; answers to this one are dropped then.
    const update = (change: (r: SwarmStopRun) => Partial<SwarmStopRun>) => {
      if (get().run !== latest) return;
      latest = { ...latest, ...change(latest) };
      set({ run: latest });
    };
    const note = (what: "latch" | "pause", slot: number, send: StopSend) =>
      update((r) => ({ [what]: { ...r[what], [slot]: send } }));

    const local = postSwarm("", "stop").then(
      ({ epoch, onAir }) => {
        update(() => ({ epoch, onAir }));
        for (const s of slots) if (s.self) note("latch", s.slot, { state: "ok" });
      },
      (error) => {
        update(() => ({ onAir: false }));
        for (const s of slots) if (s.self) note("latch", s.slot, { state: "failed", reason: swarmFailure(error) });
      },
    );
    const perSlot = slots.flatMap(({ slot, self }) => {
      const base = bases.get(slot);
      if (base == null) return [];
      const pause = flightCommand(base, "pausemission").then(
        (refusal) => note("pause", slot, refusal === null ? { state: "ok" } : { state: "failed", reason: refusal }),
        (error) => note("pause", slot, { state: "failed", reason: swarmFailure(error) }),
      );
      if (self) return [pause];
      const latch = postSwarm(base, "stop").then(
        () => note("latch", slot, { state: "ok" }),
        (error) => note("latch", slot, { state: "failed", reason: swarmFailure(error) }),
      );
      return [pause, latch];
    });
    await Promise.all([local, ...perSlot]);
  },

  async resume(groundStation) {
    const slots = get().view?.slots ?? [];
    const result: SwarmResumeResult = { failure: null, handedBack: 0, refused: [] };
    try {
      await postSwarm("", "resume");
    } catch (error) {
      return { ...result, failure: swarmFailure(error) };
    }
    set({ run: null });
    // The latch is off; each pilot still holds until it is handed back.
    await Promise.all(
      slots.map(async (s) => {
        const base = slotBase(s, groundStation);
        if (base === null) {
          result.refused.push({ slot: s.slot, reason: null });
          return;
        }
        const reason = await flightCommand(base, "swarmresume").catch(swarmFailure);
        if (reason === null) result.handedBack += 1;
        else result.refused.push({ slot: s.slot, reason });
      }),
    );
    return result;
  },
}));

/** One verdict per slot at `now`: of the stop sent from here, else of the one
 *  this node holds. */
export function swarmVerdicts(
  { view, readAt, run }: Pick<SwarmStopStore, "view" | "readAt" | "run">,
  now: number,
): { slot: SwarmSlot; verdict: SlotStopVerdict }[] {
  const heard = new Map(view?.slots.map((s) => [s.slot, s.reading]));
  const held = view?.held?.latched ? view.held.epoch : null;
  return (run?.slots ?? view?.slots ?? []).map((slot) => {
    const reading = heard.get(slot.slot) ?? null;
    return {
      slot,
      verdict: slotStopVerdict({
        epoch: run ? run.epoch : held,
        latch: run?.latch[slot.slot] ?? { state: "none" },
        pause: run?.pause[slot.slot] ?? { state: "none" },
        reading: reading && { ...reading, ageMs: reading.ageMs + Math.max(0, now - readAt) },
        elapsedMs: run ? now - run.sentAt : Infinity,
      }),
    };
  });
}
