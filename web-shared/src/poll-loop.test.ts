import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { pollLoop } from "./poll-loop";

/** A page whose visibility the test flips. */
class FakePage extends EventTarget {
  hidden = false;
  show(visible: boolean) {
    this.hidden = !visible;
    this.dispatchEvent(new Event("visibilitychange"));
  }
}

let page: FakePage;

beforeEach(() => {
  vi.useFakeTimers();
  page = new FakePage();
  vi.stubGlobal("document", page);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("pollLoop", () => {
  it("keeps one chain through quick hides and shows, with a request in flight or a tick due", async () => {
    let release = () => {};
    const slow = new Promise<void>((resolve) => {
      release = resolve;
    });
    const run = vi.fn(() => slow);
    const stop = pollLoop(run, () => 1_000);
    for (let i = 0; i < 5; i++) {
      page.show(false);
      page.show(true);
    }
    expect(run).toHaveBeenCalledTimes(1);

    run.mockImplementation(() => Promise.resolve());
    release();
    await vi.advanceTimersByTimeAsync(0);
    for (let i = 0; i < 5; i++) {
      page.show(false);
      page.show(true);
    }
    await vi.advanceTimersByTimeAsync(10_000);
    expect(run).toHaveBeenCalledTimes(11);
    stop();
  });

  it("pauses while hidden and polls at once on return", async () => {
    const run = vi.fn(() => Promise.resolve());
    const stop = pollLoop(run, () => 1_000);
    await vi.advanceTimersByTimeAsync(0);
    page.show(false);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(run).toHaveBeenCalledTimes(1);
    page.show(true);
    expect(run).toHaveBeenCalledTimes(2);
    stop();
  });

  it("keeps its cadence after a failed run and stops for good", async () => {
    const run = vi.fn(() => Promise.reject(new Error("down")));
    const stop = pollLoop(run, () => 1_000);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(run).toHaveBeenCalledTimes(3);
    stop();
    page.show(true);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(run).toHaveBeenCalledTimes(3);
  });
});
