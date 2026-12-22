import { describe, expect, it } from "vitest";

import { pushSample, sparkPoints, type TimePoint } from "./time-series";

describe("sample ring", () => {
  it("spans 60 s whatever the poll interval", () => {
    let ring: readonly TimePoint[] = [];
    for (let t = 0; t <= 300; t += 5) ring = pushSample(ring, t, t);
    expect(ring[0].time).toBe(240);
    expect(ring).toHaveLength(13);
  });

  it("keeps a sample whose value did not change, so time is not compressed", () => {
    const ring = pushSample(pushSample([], 1, 12.4), 2, 12.4);
    expect(ring.map((p) => p.time)).toEqual([1, 2]);
  });

  it("treats a missing reading as a gap, not a zero, and still ages the rest", () => {
    const ring = pushSample([], 1, 4);
    expect(pushSample(ring, 2, null)).toBe(ring);
    expect(pushSample(ring, 3, Number.NaN)).toBe(ring);
    expect(pushSample(ring, 100, null)).toEqual([]);
  });
});

describe("sparkline points", () => {
  it("places samples by time, with now at the right edge", () => {
    const points = [
      { time: 40, value: 0 },
      { time: 70, value: 10 },
      { time: 100, value: 10 },
    ];
    expect(sparkPoints(points, 100, 60, 20)).toBe("0.0,20.0 30.0,0.0 60.0,0.0");
  });

  it("scrolls a dead source's samples out of the window", () => {
    const points = [
      { time: 1, value: 1 },
      { time: 2, value: 2 },
    ];
    expect(sparkPoints(points, 30, 60, 20)).not.toBe("");
    expect(sparkPoints(points, 90, 60, 20)).toBe("");
  });

  it("draws a mid line for a flat series", () => {
    const flat = [
      { time: 0, value: 5 },
      { time: 60, value: 5 },
    ];
    expect(sparkPoints(flat, 60, 100, 20)).toBe("0.0,10.0 100.0,10.0");
  });
});
