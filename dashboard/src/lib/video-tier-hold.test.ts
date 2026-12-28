import { readFileSync } from "node:fs";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { LEASE_OWNER } from "@/lib/lease-owner";
import { PANEL_TIER_HOLD, panelWantsMainTier } from "@/lib/video-tier-hold";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { bindMainTierHold, TIER_RELEASE_GRACE_MS, VIDEO_TIER_PATH, type VisibilitySource } from "@ados/web-shared/main-tier-hold.ts";

vi.mock("@ados/web-shared/api-fetch.ts", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  apiFetch: vi.fn(),
}));

const fetchMock = vi.mocked(apiFetch);
const calls = () => fetchMock.mock.calls.map(([p, opts]) => `${opts?.method ?? "GET"} ${p}`);

beforeEach(() => {
  vi.useFakeTimers();
  fetchMock.mockReset();
  fetchMock.mockResolvedValue({ tier: "main", leases: [{ holder: LEASE_OWNER }] });
});
afterEach(() => {
  vi.useRealTimers();
});

describe("the Video panel's tier hold", () => {
  it("is taken while the page is visible and released when it is hidden", async () => {
    const listeners = new Set<() => void>();
    const page = {
      visibilityState: "visible",
      addEventListener: (_t: string, cb: () => void) => void listeners.add(cb),
      removeEventListener: (_t: string, cb: () => void) => void listeners.delete(cb),
    };
    const unbind = bindMainTierHold(PANEL_TIER_HOLD, page as VisibilitySource);
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledWith(VIDEO_TIER_PATH, {
      method: "POST",
      body: { tier: "main", holder: LEASE_OWNER, ttl_s: 30 },
      skipAuthSignal: true,
      timeoutMs: 12_000,
    });

    page.visibilityState = "hidden";
    for (const cb of [...listeners]) cb();
    await vi.advanceTimersByTimeAsync(TIER_RELEASE_GRACE_MS);
    const release = `DELETE ${VIDEO_TIER_PATH}?holder=${encodeURIComponent(LEASE_OWNER)}`;
    expect(calls()).toContain(release);

    page.visibilityState = "visible";
    for (const cb of [...listeners]) cb();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls().filter((c) => c.startsWith("POST"))).toHaveLength(2);

    // Unmounting the panel lets go too.
    unbind();
    await vi.advanceTimersByTimeAsync(TIER_RELEASE_GRACE_MS);
    expect(calls().filter((c) => c === release)).toHaveLength(2);
  });

  it("is wanted while the panel has a stream to show on a node that serves the tier", () => {
    expect(panelWantsMainTier(true, "drone")).toBe(true);
    expect(panelWantsMainTier(false, "drone")).toBe(false);
    expect(panelWantsMainTier(true, "ground_station")).toBe(false);
    expect(panelWantsMainTier(true, null)).toBe(false);
  });

  it("is held by the Video panel itself", () => {
    const panel = readFileSync(path.resolve(__dirname, "../components/panels/video-panel.tsx"), "utf8");
    expect(panel).toMatch(/useMainTierHold\(PANEL_TIER_HOLD, panelWantsMainTier\(/);
  });
});
