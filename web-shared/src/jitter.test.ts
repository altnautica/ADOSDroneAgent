import { describe, expect, it } from "vitest";

import {
  CLEAN_WINDOWS_TO_RELAX,
  JITTER_ESCALATE_MS,
  JITTER_TARGET_LADDER_MS,
  JITTER_TARGET_MAX_MS,
  MIN_DWELL_MS,
  RELAX_DWELL_MS,
  applyJitterTarget,
  initialJitterState,
  jitterSampleBetween,
  jitterTargetForRung,
  jitterTunedReader,
  nextJitterTarget,
  type JitterControllerState,
  type JitterSample,
} from "./jitter";
import type { InboundVideoCounters } from "./video-stats";

const clean = (nowMs: number): JitterSample => ({ freezeDelta: 0, rtpJitterMs: 2, lossFraction: 0, nowMs });

const counters = (over: Partial<InboundVideoCounters> = {}): InboundVideoCounters => ({
  framesReceived: 0,
  framesDecoded: 0,
  framesDropped: 0,
  totalInterFrameDelay: 0,
  totalSquaredInterFrameDelay: 0,
  jitterBufferDelay: 0,
  jitterBufferEmittedCount: 0,
  bytesReceived: 0,
  packetsReceived: 0,
  packetsLost: 0,
  jitter: 0,
  freezeCount: 0,
  decoderImplementation: null,
  codec: null,
  frameWidth: 0,
  frameHeight: 0,
  ...over,
});

describe("nextJitterTarget", () => {
  it("starts with no floor and steps up to 100 ms on a freeze", () => {
    expect(jitterTargetForRung(initialJitterState().rung)).toBe(0);
    const d = nextJitterTarget(initialJitterState(), { ...clean(1000), freezeDelta: 1 });
    expect(d).toMatchObject({ targetMs: 100, changed: true, reason: "freeze" });
  });

  it("keeps no floor on a clean or mildly jittery link", () => {
    let state: JitterControllerState = initialJitterState();
    for (let t = 1000; t <= 40_000; t += 1000) {
      const d = nextJitterTarget(state, { ...clean(t), rtpJitterMs: t % 2000 ? 2 : 20 });
      expect(d.changed).toBe(false);
      state = d;
    }
    expect(state.rung).toBe(0);
  });

  it("holds a step for the relax dwell, then relaxes back to no floor", () => {
    let state: JitterControllerState = nextJitterTarget(initialJitterState(), { ...clean(0), freezeDelta: 1 });
    expect(state.rung).toBe(1);
    let t = 0;
    // Ten clean windows pass before 15 s: the step holds.
    for (let i = 0; i < CLEAN_WINDOWS_TO_RELAX + 2; i += 1) {
      t += 1000;
      state = nextJitterTarget(state, clean(t));
    }
    expect(t).toBeLessThan(RELAX_DWELL_MS);
    expect(state.rung).toBe(1);
    let relaxed = null;
    while (t < RELAX_DWELL_MS) {
      t += 1000;
      const d = nextJitterTarget(state, clean(t));
      if (d.changed) relaxed = d;
      state = d;
    }
    expect(relaxed).toMatchObject({ targetMs: 0, reason: "sustained-clean" });
  });

  it("steps up on RTP jitter of a frame period and on packet loss, naming the cause", () => {
    const start = initialJitterState();
    expect(nextJitterTarget(start, { ...clean(1000), rtpJitterMs: JITTER_ESCALATE_MS }).reason).toBe("jitter");
    expect(nextJitterTarget(start, { ...clean(1000), lossFraction: 0.05 }).reason).toBe("loss");
  });

  it("steps at most once per dwell, up to the top of the ladder and no further", () => {
    const freeze = (state: JitterControllerState, nowMs: number) =>
      nextJitterTarget(state, { ...clean(nowMs), freezeDelta: 1 });
    const first = freeze(initialJitterState(), 10_000);
    expect(freeze(first, 10_500)).toMatchObject({ rung: 1, changed: false });
    let state: JitterControllerState = first;
    for (let i = 1; i <= 6; i += 1) state = freeze(state, 10_000 + i * MIN_DWELL_MS);
    expect(state.rung).toBe(JITTER_TARGET_LADDER_MS.length - 1);
    expect(jitterTargetForRung(99)).toBe(JITTER_TARGET_LADDER_MS[JITTER_TARGET_LADDER_MS.length - 1]);
    expect(jitterTargetForRung(-5)).toBe(0);
  });

  it("starts the clean run over when harm reappears inside the dwell", () => {
    let state: JitterControllerState = nextJitterTarget(initialJitterState(), { ...clean(0), freezeDelta: 1 });
    for (let i = 1; i < CLEAN_WINDOWS_TO_RELAX; i += 1) state = nextJitterTarget(state, clean(i * 250));
    expect(state.cleanWindows).toBe(CLEAN_WINDOWS_TO_RELAX - 1);
    state = nextJitterTarget(state, { ...clean(2600), freezeDelta: 1 });
    expect(state).toMatchObject({ rung: 1, cleanWindows: 0 });
    expect(nextJitterTarget(state, clean(2850)).cleanWindows).toBe(1);
  });

  it("only ever climbs on a link that freezes every few seconds", () => {
    let state = initialJitterState();
    for (let now = 1000; now <= 120_000; now += 1000) {
      const next = nextJitterTarget(state, { ...clean(now), freezeDelta: now % 6000 === 0 ? 1 : 0 });
      expect(next.rung).toBeGreaterThanOrEqual(state.rung);
      state = next;
    }
    expect(state.rung).toBe(JITTER_TARGET_LADDER_MS.length - 1);
  });
});

describe("applyJitterTarget", () => {
  interface Tunable {
    track: { kind: string };
    jitterBufferTarget?: number;
    playoutDelayHint?: number;
  }
  const pcWith = (...receivers: Tunable[]) => ({ getReceivers: () => receivers as unknown as RTCRtpReceiver[] });

  it("writes milliseconds to one knob and seconds to the other", () => {
    const r: Tunable = { track: { kind: "video" }, jitterBufferTarget: 0, playoutDelayHint: 0 };
    expect(applyJitterTarget(pcWith(r), 120)).toBe(1);
    expect(r).toMatchObject({ jitterBufferTarget: 120, playoutDelayHint: 0.12 });
  });

  it("clamps a depth the setter would refuse", () => {
    const r: Tunable = { track: { kind: "video" }, jitterBufferTarget: 0 };
    applyJitterTarget(pcWith(r), 99_999);
    expect(r.jitterBufferTarget).toBe(JITTER_TARGET_MAX_MS);
  });

  it("counts only the video receivers that took it", () => {
    const audio: Tunable = { track: { kind: "audio" }, jitterBufferTarget: 0 };
    expect(applyJitterTarget(pcWith(audio, { track: { kind: "video" } }), 200)).toBe(0);
    expect(audio.jitterBufferTarget).toBe(0);
  });

  it("survives a connection that is already closed", () => {
    const closed = {
      getReceivers: () => {
        throw new Error("closed");
      },
    };
    expect(applyJitterTarget(closed, 60)).toBe(0);
  });
});

describe("jitterSampleBetween", () => {
  it("reads loss, jitter and freezes from the deltas", () => {
    const s = jitterSampleBetween(
      counters({ packetsReceived: 100, packetsLost: 1, freezeCount: 2 }),
      counters({ packetsReceived: 196, packetsLost: 5, freezeCount: 3, jitter: 0.012 }),
      5000,
    );
    expect(s.freezeDelta).toBe(1);
    expect(s.rtpJitterMs).toBeCloseTo(12);
    expect(s.lossFraction).toBeCloseTo(4 / 100);
    expect(s.nowMs).toBe(5000);
  });

  it("clamps counters that went backwards (a new receiver) to no change", () => {
    const s = jitterSampleBetween(
      counters({ packetsReceived: 500, packetsLost: 9, freezeCount: 4 }),
      counters({ packetsReceived: 10, packetsLost: 0, freezeCount: 0 }),
      0,
    );
    expect(s.freezeDelta).toBe(0);
    expect(s.lossFraction).toBe(0);
  });
});

describe("jitterTunedReader", () => {
  it("retunes the video receiver only when the decision changes the depth", async () => {
    const readings = [
      counters({ packetsReceived: 100 }),
      counters({ packetsReceived: 200 }),
      counters({ packetsReceived: 300, freezeCount: 1 }),
      counters({ packetsReceived: 400, freezeCount: 1 }),
    ];
    let i = 0;
    const receiver = { track: { kind: "video" }, jitterBufferTarget: null as number | null };
    const writes: number[] = [];
    const tunable = new Proxy(receiver, {
      set(target, key, value) {
        if (key === "jitterBufferTarget") writes.push(value as number);
        return Reflect.set(target, key, value);
      },
    });
    const pc = {
      getStats: async () => new Map([["v", { type: "inbound-rtp", kind: "video", ...readings[i++] }]]) as unknown as RTCStatsReport,
      getReceivers: () => [tunable] as unknown as RTCRtpReceiver[],
    };
    let now = 0;
    const read = jitterTunedReader(pc, () => (now += 1000));

    expect(await read()).toMatchObject({ packetsReceived: 100 });
    await read(); // clean: no change
    expect(writes).toEqual([]);
    await read(); // a freeze: one step up from no floor
    expect(writes).toEqual([100]);
    await read(); // clean again, inside the dwell: no change
    expect(writes).toEqual([100]);
    expect(receiver.jitterBufferTarget).toBe(100);
  });
});
