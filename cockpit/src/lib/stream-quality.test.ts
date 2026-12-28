// @vitest-environment happy-dom
// The Feed's tier hold: the Feed takes this window's `main` lease on every
// stream quality (Auto included) while it shows, renews it, retries a failed
// renewal, and lets go when it unmounts; High pins a second lease that load()
// picks back up when the node lists it.

import { readFileSync } from "node:fs";
import path from "node:path";
import { createElement } from "react";
import { act } from "react-dom/test-utils";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { LEASE_OWNER } from "@/lib/lease-owner";
import { FEED_HOLDER, streamQualityOf, useFeedMainTierHold, useStreamQualityStore } from "@/lib/stream-quality";
import { ApiError, apiFetch } from "@ados/web-shared/api-fetch.ts";
import { TIER_LEASE_S, TIER_RELEASE_GRACE_MS, TIER_RENEW_MS, VIDEO_TIER_PATH } from "@ados/web-shared/main-tier-hold.ts";
import { invalidateProfile } from "@ados/web-shared/use-profile.ts";

vi.mock("@ados/web-shared/api-fetch.ts", async (importOriginal) => ({
  ...(await importOriginal<Record<string, unknown>>()),
  apiFetch: vi.fn(),
}));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const fetchMock = vi.mocked(apiFetch);
const flush = () => act(() => vi.advanceTimersByTimeAsync(0));
const advance = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

/** The requests so far for `holder`: `POST` (create/renew) or `DELETE`. */
function requests(holder: string): string[] {
  return fetchMock.mock.calls.flatMap(([p, opts]) => {
    const body = opts?.body;
    const bodyHolder = body && typeof body === "object" && "holder" in body ? body.holder : undefined;
    if (opts?.method === "POST" && bodyHolder === holder) return ["POST"];
    if (opts?.method === "DELETE" && p === `${VIDEO_TIER_PATH}?holder=${encodeURIComponent(holder)}`) return ["DELETE"];
    return [];
  });
}

function FeedSurface() {
  useFeedMainTierHold();
  return null;
}

let host: HTMLDivElement | null = null;
let root: Root;

async function mountFeed() {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => root.render(createElement(FeedSurface)));
}

async function unmountFeed() {
  if (!host) return;
  await act(async () => root.unmount());
  host.remove();
  host = null;
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout", "Date"] });
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "visible" });
  window.history.replaceState(null, "", "/cockpit/");
  fetchMock.mockReset();
  fetchMock.mockResolvedValue({ tier: "main", leases: [] });
  useStreamQualityStore.setState({ quality: null });
});

afterEach(async () => {
  await unmountFeed();
  window.history.replaceState(null, "", "/cockpit/");
  await act(() => useStreamQualityStore.getState().set("auto"));
  await advance(TIER_RELEASE_GRACE_MS * 2);
  vi.useRealTimers();
});

describe("the Feed's tier hold", () => {
  it("is taken on Auto when the Feed mounts, renewed, and released after it unmounts", async () => {
    expect(useStreamQualityStore.getState().quality).not.toBe("high");
    await mountFeed();
    await flush();
    expect(fetchMock).toHaveBeenCalledWith(VIDEO_TIER_PATH, {
      method: "POST",
      body: { tier: "main", holder: FEED_HOLDER, ttl_s: TIER_LEASE_S },
      skipAuthSignal: true,
      timeoutMs: 12_000,
    });
    await advance(TIER_RENEW_MS);
    expect(requests(FEED_HOLDER)).toEqual(["POST", "POST"]);
    await unmountFeed();
    await advance(TIER_RELEASE_GRACE_MS);
    expect(requests(FEED_HOLDER)).toEqual(["POST", "POST", "DELETE"]);
  });

  it("retries a failed renewal within 2 s rather than letting the lease lapse", async () => {
    await mountFeed();
    await flush();
    fetchMock.mockRejectedValueOnce(new ApiError("503", 503, null));
    await advance(TIER_RENEW_MS);
    expect(requests(FEED_HOLDER)).toEqual(["POST", "POST"]);
    await advance(2000);
    expect(requests(FEED_HOLDER)).toEqual(["POST", "POST", "POST"]);
  });

  it("names a holder distinct from this window's pinned lease", () => {
    expect(FEED_HOLDER).not.toBe(LEASE_OWNER);
    expect(FEED_HOLDER.startsWith(LEASE_OWNER)).toBe(true);
    expect(FEED_HOLDER).toMatch(/^[A-Za-z0-9._:-]{1,64}$/);
  });

  it("is never taken in demo mode", async () => {
    window.history.replaceState(null, "", "/cockpit/?demo=1");
    await mountFeed();
    await advance(TIER_RENEW_MS * 2);
    expect(requests(FEED_HOLDER)).toEqual([]);
  });

  it("is never taken on a ground station, which has no tier route", async () => {
    invalidateProfile();
    fetchMock.mockImplementation(async (p) => (p === "/api/pairing/info" ? { profile: "ground_station" } : { tier: "main", leases: [] }));
    try {
      await mountFeed();
      await advance(TIER_RENEW_MS * 2);
      expect(fetchMock).toHaveBeenCalledWith("/api/pairing/info", expect.anything());
      expect(requests(FEED_HOLDER)).toEqual([]);
    } finally {
      invalidateProfile();
    }
  });

  it("lives on the Feed screen itself, which the kiosk display runs too", () => {
    const feed = readFileSync(path.resolve(__dirname, "../components/screens/feed-screen.tsx"), "utf8");
    expect(feed).toContain("useFeedMainTierHold()");
  });
});

describe("the High stream quality (a pinned lease)", () => {
  it("pins this window's lease and Auto releases it", async () => {
    fetchMock.mockResolvedValue({ tier: "main", leases: [{ holder: LEASE_OWNER }] });
    await act(() => useStreamQualityStore.getState().set("high"));
    expect(useStreamQualityStore.getState().quality).toBe("high");
    expect(requests(LEASE_OWNER)).toEqual(["POST"]);
    await advance(TIER_RENEW_MS);
    expect(requests(LEASE_OWNER)).toEqual(["POST", "POST"]);
    fetchMock.mockResolvedValue({ tier: "thumb", leases: [] });
    await act(() => useStreamQualityStore.getState().set("auto"));
    await flush();
    expect(useStreamQualityStore.getState().quality).toBe("auto");
    expect(requests(LEASE_OWNER)).toEqual(["POST", "POST", "DELETE"]);
  });

  it("load() restarts the renewal when the node already lists this window's lease", async () => {
    fetchMock.mockImplementation(async (_p, opts) =>
      opts?.method === "DELETE" ? { leases: [] } : { tier: "main", leases: [{ holder: LEASE_OWNER }] },
    );
    await act(() => useStreamQualityStore.getState().load());
    expect(useStreamQualityStore.getState().quality).toBe("high");
    await flush();
    expect(requests(LEASE_OWNER)).toEqual(["POST"]);
    await advance(TIER_RENEW_MS * 2);
    expect(requests(LEASE_OWNER)).toEqual(["POST", "POST", "POST"]);
  });

  it("reads High only from this window's pinned lease", () => {
    expect(streamQualityOf({ leases: [{ holder: LEASE_OWNER }] }, LEASE_OWNER)).toBe("high");
    expect(streamQualityOf({ leases: [{ holder: FEED_HOLDER }] }, LEASE_OWNER)).toBe("auto");
  });
});
