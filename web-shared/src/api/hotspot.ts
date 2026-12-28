/**
 * The setup access point's network name.
 *
 * The agent resolves this itself and publishes the name the radio broadcasts,
 * or will once the hotspot is on, as `network.hotspot_ssid` on the status
 * payload, including when an operator has configured something other than the
 * default.
 *
 * Rebuilding the name here from the device id would agree with the shipped
 * default and disagree with every configured one, and an operator who cannot
 * find the network we named is worse off than one told we do not know it. So
 * this reports what the agent published, or reports that it has nothing.
 *
 * @module lib/hotspot
 */

import type { NetworkStatus } from "../agent-api.generated";
import type { GsApLeg } from "./uplink";

export type HotspotSsid =
  | { known: true; ssid: string; iface: string | null }
  | { known: false; iface: string | null };

/** Read the access point name the agent published, if it published one.
 *
 * On a ground station the live AP leg of `/api/v1/ground-station/network`
 * (`ap`) also names the interfaces the hotspot runs on, one per radio. `iface`
 * is null when none is known. */
export function resolveHotspotSsid(
  network: NetworkStatus | undefined,
  ap: GsApLeg | null | undefined,
): HotspotSsid {
  const ifaces = (ap?.radios ?? []).flatMap((radio) => radio.iface ?? []);
  const iface = ifaces.join(", ") || null;
  const ssid = ap?.ssid?.trim() || network?.hotspot_ssid?.trim();
  if (!ssid) return { known: false, iface };
  return { known: true, ssid, iface };
}

/** Whether turning the access point on takes the only Wi-Fi radio away from
 * a client link. True unless the AP guard counted two or more Wi-Fi radios,
 * so an unread count keeps the warning. */
export function hotspotSharesRadio(ap: GsApLeg | null | undefined): boolean {
  const count = ap?.wifi_phy_count;
  return !(typeof count === "number" && count >= 2);
}
