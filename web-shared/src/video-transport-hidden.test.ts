// A page nobody sees: its video session closes after a short grace, nothing is
// dialled while it stays hidden, and it plays again the moment it is shown.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createVideoTransport, VIDEO_HIDDEN_GRACE_MS } from "./video-transport";

class FakePage {
  visibilityState: DocumentVisibilityState = "visible";
  private listeners = new Set<() => void>();
  addEventListener(_type: "visibilitychange", cb: () => void): void {
    this.listeners.add(cb);
  }
  removeEventListener(_type: "visibilitychange", cb: () => void): void {
    this.listeners.delete(cb);
  }
  set(state: DocumentVisibilityState): void {
    this.visibilityState = state;
    for (const cb of this.listeners) cb();
  }
}

function play(page: FakePage, ok: () => boolean = () => true) {
  const at: number[] = [];
  let open = 0;
  let onFrame: () => void = () => {};
  const transport = createVideoTransport({
    order: ["whep"],
    whepUrl: "/whep",
    hlsUrl: "",
    video: { videoWidth: 640, videoHeight: 360, srcObject: null } as unknown as HTMLVideoElement,
    page,
    watchFrames: (_el, cb) => {
      onFrame = () => cb();
      return () => {
        onFrame = () => {};
      };
    },
    dial: async () => {
      at.push(Date.now());
      if (!ok()) return { ok: false, error: "refused" };
      open += 1;
      return {
        ok: true,
        session: {
          close: () => {
            open -= 1;
          },
        },
      };
    },
  });
  transport.start();
  return { transport, at, open: () => open, frame: () => onFrame() };
}

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe("video on a hidden page", () => {
  it("closes the session after the grace, stays quiet, and dials at once when shown", async () => {
    const page = new FakePage();
    const p = play(page);
    await vi.advanceTimersByTimeAsync(0);
    p.frame();
    page.set("hidden");
    await vi.advanceTimersByTimeAsync(VIDEO_HIDDEN_GRACE_MS - 1);
    expect(p.open()).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(p.open()).toBe(0);
    await vi.advanceTimersByTimeAsync(120_000);
    expect(p.at).toHaveLength(1);

    const shownAt = Date.now();
    page.set("visible");
    await vi.advanceTimersByTimeAsync(0);
    expect(p.at).toHaveLength(2);
    expect(p.at[1]).toBe(shownAt);
    p.frame();
    expect(p.transport.snapshot().state).toBe("live");
  });

  it("keeps the session through a short look away, and does not count it as a stall", async () => {
    const page = new FakePage();
    const p = play(page);
    await vi.advanceTimersByTimeAsync(0);
    p.frame();
    page.set("hidden");
    await vi.advanceTimersByTimeAsync(4500);
    page.set("visible");
    await vi.advanceTimersByTimeAsync(1000);
    expect(p.transport.snapshot().state).toBe("live");
    p.frame();
    await vi.advanceTimersByTimeAsync(2000);
    expect(p.at).toHaveLength(1);
    expect(p.open()).toBe(1);
  });

  it("stops retrying a failed feed while hidden", async () => {
    const page = new FakePage();
    const p = play(page, () => false);
    await vi.advanceTimersByTimeAsync(0);
    page.set("hidden");
    await vi.advanceTimersByTimeAsync(VIDEO_HIDDEN_GRACE_MS);
    const dialled = p.at.length;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(p.at).toHaveLength(dialled);
  });

  it("does not dial from a tab opened in the background until it is shown", async () => {
    const page = new FakePage();
    page.visibilityState = "hidden";
    const p = play(page);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(p.at).toHaveLength(0);
    page.set("visible");
    await vi.advanceTimersByTimeAsync(0);
    expect(p.open()).toBe(1);
  });

  it("a stopped transport ignores the page being shown", async () => {
    const page = new FakePage();
    const p = play(page);
    await vi.advanceTimersByTimeAsync(0);
    page.set("hidden");
    await vi.advanceTimersByTimeAsync(VIDEO_HIDDEN_GRACE_MS);
    p.transport.stop();
    page.set("visible");
    await vi.advanceTimersByTimeAsync(10_000);
    expect(p.at).toHaveLength(1);
  });
});
