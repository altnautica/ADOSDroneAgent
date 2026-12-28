import { describe, expect, it } from "vitest";

import { hotspotSharesRadio, resolveHotspotSsid } from "../api/hotspot";

describe("resolveHotspotSsid", () => {
  const radio = (id: string, iface: string | null) => ({ id, iface, channel: 36, up: iface !== null, error: null });

  it("names the live AP and every interface it runs on", () => {
    const out = resolveHotspotSsid(
      { hotspot_ssid: "ADOS-GS-DFEE" } as never,
      { ssid: "ADOS-GS-FIELD", radios: [radio("a", "wlan1"), radio("b", null), radio("c", "wlan2")] },
    );
    expect(out).toEqual({ known: true, ssid: "ADOS-GS-FIELD", iface: "wlan1, wlan2" });
  });

  it("uses the name on the status payload without an AP leg, with no interface claim", () => {
    expect(resolveHotspotSsid({ hotspot_ssid: "ADOS-GS-ABCD" } as never, null)).toEqual({
      known: true,
      ssid: "ADOS-GS-ABCD",
      iface: null,
    });
  });

  it("says it does not know the name before either has arrived", () => {
    expect(resolveHotspotSsid(undefined, undefined)).toEqual({ known: false, iface: null });
    expect(resolveHotspotSsid({ hotspot_ssid: "" } as never, null)).toEqual({ known: false, iface: null });
  });
});

describe("hotspotSharesRadio", () => {
  it("warns unless the AP guard counted two or more Wi-Fi radios", () => {
    expect(hotspotSharesRadio(null)).toBe(true);
    expect(hotspotSharesRadio({ wifi_phy_count: null })).toBe(true);
    expect(hotspotSharesRadio({ wifi_phy_count: 1 })).toBe(true);
    expect(hotspotSharesRadio({ wifi_phy_count: 2 })).toBe(false);
    expect(hotspotSharesRadio({ wifi_phy_count: 3 })).toBe(false);
  });
});
