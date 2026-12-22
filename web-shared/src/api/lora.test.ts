import { describe, expect, it } from "vitest";

import { beaconReading, type LoraBeacon } from "./lora";

const beacon: LoraBeacon = {
  node_id: 42,
  kind: "beacon",
  battery_pct: null,
  mode: "AUTO",
  rssi_dbm: -97,
  snr_db: 6.25,
  received_at_ms: 10_000,
};

describe("beaconReading", () => {
  it("shows a dash for a beacon heard without a signal reading", () => {
    expect(beaconReading(beacon, 13_000)).toEqual({ id: 42, age: 3, rssi: -97, snr: "6.3" });
    expect(beaconReading({ ...beacon, rssi_dbm: null, snr_db: null }, 13_000)).toMatchObject({ rssi: "—", snr: "—" });
  });
});
