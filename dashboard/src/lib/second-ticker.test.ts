import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { secondNow, subscribeSecond } from "@/lib/second-ticker";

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

describe("second ticker", () => {
  it("runs one timer for every reader, however often the page is hidden and shown", () => {
    const a = vi.fn();
    const b = vi.fn();
    const stopA = subscribeSecond(a);
    const stopB = subscribeSecond(b);
    for (let i = 0; i < 5; i++) {
      page.show(false);
      page.show(true);
    }
    expect(vi.getTimerCount()).toBe(1);
    a.mockClear();
    vi.advanceTimersByTime(3_000);
    expect(a).toHaveBeenCalledTimes(3);
    stopA();
    stopB();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("stops while hidden and reads the time again on return", () => {
    const seen = vi.fn();
    const stop = subscribeSecond(seen);
    page.show(false);
    seen.mockClear();
    vi.advanceTimersByTime(60_000);
    expect(seen).not.toHaveBeenCalled();
    page.show(true);
    expect(seen).toHaveBeenCalledTimes(1);
    expect(secondNow()).toBe(Date.now());
    stop();
  });
});
