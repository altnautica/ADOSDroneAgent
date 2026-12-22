import { afterEach, expect, it, vi } from "vitest";

import { beaconReading } from "./api/lora";
import { apiFetch } from "./api-fetch";
import { fmtRelativeTime } from "./format";
import { fromNodeUnix, nodeNowMs } from "./node-clock";

/** Make a request the node answers with `nodeMs` as its own time. */
async function hearFrom(nodeMs: number) {
  vi.stubGlobal("fetch", async () => new Response("{}", { headers: { date: new Date(nodeMs).toUTCString() } }));
  await apiFetch("/api/version");
}

afterEach(async () => {
  await hearFrom(Date.now());
  vi.unstubAllGlobals();
});

it("ages a time the node stamped against the node's clock, not the browser's", async () => {
  const node = 1_000_000_000;
  await hearFrom(node);
  expect(Math.abs(nodeNowMs() - node)).toBeLessThan(1500);
  expect(fmtRelativeTime(node - 60_000)).toBe("1m ago");
  const beacon = { node_id: 1, kind: "beacon", battery_pct: null, mode: null, rssi_dbm: null, snr_db: null, received_at_ms: node - 5000 };
  expect(beaconReading(beacon, Date.now()).age).toBeLessThan(8);
  expect(Math.abs(fromNodeUnix(node / 1000) - Date.now() / 1000)).toBeLessThan(1.5);
});

it("ignores a difference the header's whole seconds can make", async () => {
  await hearFrom(Date.now() - 900);
  expect(Math.abs(nodeNowMs() - Date.now())).toBeLessThan(100);
});
