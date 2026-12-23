import { describe, expect, it } from "vitest";

import { configKeyLabel, configLabel, configPath } from "./config-words";

describe("config words", () => {
  it.each([
    ["voltage_drop_mv_per_s", "Voltage drop (mV/s)"],
    ["repairs_per_window", "Repairs per window"],
    ["tx_power_max_dbm", "TX power max (dBm)"],
    ["mdns_enabled", "mDNS enabled"],
    ["bat_iface", "Bat interface"],
    ["wifi_selfheal", "Wi-Fi self-heal"],
    // A lone unit word is a name, not a unit.
    ["m", "M"],
  ])("%s reads %s", (key, label) => expect(configLabel(key)).toBe(label));

  it("names the block of a leaf that says nothing alone", () => {
    expect(configKeyLabel("video.recording.enabled")).toBe("Recording enabled");
    expect(configKeyLabel("network.regulatory.mode")).toBe("Regulatory mode");
    expect(configKeyLabel("video.camera.bitrate_kbps")).toBe("Bitrate (kbps)");
  });

  it("writes a dotted key as a trail", () => {
    expect(configPath("ground_station.ui")).toBe("Ground station › UI");
  });
});
