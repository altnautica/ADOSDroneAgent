import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { settleGate } from "./apply-form";
import { idleCommit, NUMBER_COMMIT_IDLE_MS, stepLeafChange } from "./guarded-leaf";

const change = { key: "a.b", value: true };

describe("stepLeafChange", () => {
  it("writes an unguarded change at once", () => {
    expect(stepLeafChange(change, false)).toEqual({ kind: "write", change });
  });

  it("holds a guarded change and sends nothing until the guard fires", () => {
    const step = stepLeafChange(change, true);
    expect(step.kind).toBe("hold");
    if (step.kind !== "hold") return;
    expect(settleGate(step.gate, false)).toBeNull();
    expect(settleGate(step.gate, true)).toEqual(change);
  });
});

describe("idleCommit", () => {
  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => void vi.useRealTimers());

  it("writes once with the last step after the pause", () => {
    const commit = vi.fn();
    const row = idleCommit(commit);
    row.push(1);
    vi.advanceTimersByTime(NUMBER_COMMIT_IDLE_MS - 1);
    row.push(2);
    vi.advanceTimersByTime(NUMBER_COMMIT_IDLE_MS);
    row.flush();
    expect(commit.mock.calls).toEqual([[2]]);
  });

  it("writes a step still waiting when the row goes away, once", () => {
    const commit = vi.fn();
    const row = idleCommit(commit);
    row.push(5);
    row.flush();
    vi.advanceTimersByTime(NUMBER_COMMIT_IDLE_MS * 2);
    expect(commit.mock.calls).toEqual([[5]]);
  });
});
