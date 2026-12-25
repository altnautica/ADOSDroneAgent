// A node that goes silent mid-request must not hold a poll, a socket dial or a
// video dial: each gives up on its own deadline.

import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { API_TIMEOUT_MS, apiFetch, SLOW_TIMEOUT_MS } from "./api-fetch";
import { startWhep, WHEP_OFFER_TIMEOUT_MS } from "./whep-session";
import { mintWsTicket, TICKET_TIMEOUT_MS } from "./ws-ticket-mint";

/** Never answers; rejects with the signal's reason, as `fetch` does. */
const silent = (_url: string, init: RequestInit) =>
  new Promise<Response>((_resolve, reject) => {
    init.signal?.addEventListener("abort", () => reject(init.signal?.reason));
  });

/** Records when a promise settled, and how. */
function watch(p: Promise<unknown>) {
  const seen: { value?: unknown; error?: unknown; done: boolean } = { done: false };
  p.then(
    (value) => Object.assign(seen, { value, done: true }),
    (error: unknown) => Object.assign(seen, { error, done: true }),
  );
  return seen;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("fetch", vi.fn(silent));
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("a request gives up after 8 s, and a slow one after its own deadline", async () => {
  const read = watch(apiFetch("/api/status"));
  const slow = watch(apiFetch("/api/services/x/restart", { method: "POST", timeoutMs: SLOW_TIMEOUT_MS }));
  await vi.advanceTimersByTimeAsync(API_TIMEOUT_MS - 1);
  expect(read.done).toBe(false);
  await vi.advanceTimersByTimeAsync(1);
  expect(read.error).toMatchObject({ name: "TimeoutError" });
  expect(slow.done).toBe(false);
  await vi.advanceTimersByTimeAsync(SLOW_TIMEOUT_MS);
  expect(slow.error).toMatchObject({ name: "TimeoutError" });
});

it("the deadline covers a body that never finishes", async () => {
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => ({
    headers: new Headers(),
    status: 200,
    ok: true,
    text: () => silent(url, init),
  }));
  const read = watch(apiFetch("/api/status"));
  await vi.advanceTimersByTimeAsync(API_TIMEOUT_MS);
  expect(read.error).toMatchObject({ name: "TimeoutError" });
});

it("the caller's own abort still ends a request at once", async () => {
  const ac = new AbortController();
  const read = watch(apiFetch("/api/status", { signal: ac.signal }));
  ac.abort();
  await vi.advanceTimersByTimeAsync(0);
  expect(read.error).toMatchObject({ name: "AbortError" });
  expect(vi.getTimerCount()).toBe(0);
});

it("a ticket mint gives up after 3 s so the caller dials bare", async () => {
  const mint = watch(mintWsTicket("pilot.control"));
  await vi.advanceTimersByTimeAsync(TICKET_TIMEOUT_MS);
  expect(mint).toMatchObject({ done: true, value: null });
});

it("a WHEP offer gives up after 8 s and closes its peer connection", async () => {
  const closed = vi.fn();
  vi.stubGlobal(
    "RTCPeerConnection",
    class {
      iceGatheringState = "complete";
      localDescription = { sdp: "v=0" };
      addTransceiver() {}
      async createOffer() {
        return {};
      }
      async setLocalDescription() {}
      getReceivers() {
        return [];
      }
      close = closed;
    },
  );
  vi.stubGlobal(
    "MediaStream",
    class {
      getTracks() {
        return [];
      }
    },
  );
  const dial = watch(startWhep("http://node.local/whep", {} as HTMLVideoElement));
  await vi.advanceTimersByTimeAsync(WHEP_OFFER_TIMEOUT_MS - 1);
  expect(dial.done).toBe(false);
  await vi.advanceTimersByTimeAsync(1);
  expect(dial.value).toMatchObject({ ok: false });
  expect(closed).toHaveBeenCalledTimes(1);
});
