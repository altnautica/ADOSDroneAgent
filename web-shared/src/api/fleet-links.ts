// The ground station's fleet: which link carries each drone, what it streams,
// and the join file that lets new drones in. A value the station could not read
// is null, never zero.

import type { InviteNetwork, RouterView } from "../agent-api.generated";
import { apiFetch } from "../api-fetch";

// The bodies of the fleet routes.

/** How much video a drone sends, from least to most. */
export type VideoTier = "thumb" | "low" | "grid" | "main";

/** The link that carries a drone's traffic; `none` = heard on neither. */
export type Bearer = "wifi" | "rtl" | "none";

export interface HotspotView {
  id: string;
  iface: string | null;
  bssid: string | null;
  channel: number;
  width_mhz: number;
  standard: string;
  up: boolean;
  /** Why the radio is not up, in words for the operator. */
  error: string | null;
  stations: number | null;
  max_stations: number;
  /** Share of the last two seconds the channel was busy, 0-100. */
  busy_pct: number | null;
}

export interface RadioAdapterView {
  id: string;
  /** `rxtx` or `rx`. */
  role: string;
  up: boolean;
}

/** One channel of the long-range radio and the adapters on it. */
export interface RadioGroupView {
  id: string;
  channel: number;
  adapters: RadioAdapterView[];
  drones: number;
  busy_pct: number | null;
  loss_pct: number | null;
}

export interface MemberVideo {
  grid_path: string | null;
  main_path: string | null;
  grid_kbps: number | null;
  main_kbps: number | null;
  last_frame_age_ms: number | null;
}

export interface FleetMember {
  slot: number;
  device_id: string;
  name: string;
  bearer: Bearer;
  /** The hotspot radio it is on. */
  ap_id: string | null;
  /** It joined over the fleet router. */
  via_router: boolean;
  /** The long-range radio group it is on. */
  group: string | null;
  signal_dbm: number | null;
  rx_mbps: number | null;
  /** Share of frames sent to it that needed a retry, 0-100. */
  retry_pct: number | null;
  tier: VideoTier;
  /** An operator fixed the tier. */
  tier_pinned: boolean;
  focus: boolean;
  /** It is changing its long-range radio group. */
  moving: boolean;
  armed: boolean | null;
  /** Charge left, 0-100. */
  battery_pct: number | null;
  system_id: number | null;
  /** Another drone reports the same system id, so commands to it are held. */
  system_id_conflict: boolean;
  detections_hz: number | null;
  /** Unix milliseconds on the station's clock. */
  last_seen_ms: number | null;
  video: MemberVideo;
}

/** The slot of a removed drone that did not confirm: it may still hold the
 *  fleet's radio key, so no new drone gets the slot. */
export interface ReservedSlot {
  slot: number;
  device_id: string;
  name: string;
  /** Why it did not confirm, in words for the operator. */
  reason: string;
  removed_at_ms: number;
}

export interface FleetSummary {
  drones: number;
  wifi: number;
  rtl: number;
  offline: number;
  focus_used: number;
  focus_max: number;
}

export interface FleetMembers {
  v: number;
  /** The drone the station's own cockpit, controller and screens follow: the
   *  operator's choice, else the only drone; null with several and none chosen. */
  selected: string | null;
  summary: FleetSummary;
  hotspots: HotspotView[];
  /** The fleet router, null while it is switched off. */
  router: RouterView | null;
  radio_groups: RadioGroupView[];
  /** Every registered drone, in slot order. */
  members: FleetMember[];
  reserved: ReservedSlot[];
}

/** The last join invite, without its secrets. It stays after it expired or was
 *  used up, until it is revoked or replaced. */
export interface FleetInvite {
  /** Whether it still admits a new drone. */
  active: boolean;
  /** Unix seconds on the station's clock, null without an invite. */
  expires_at: number | null;
  uses: number;
  max_uses: number;
  /** The drones it admitted, oldest first. */
  joined: { device_id: string; name: string; slot: number; at_ms: number }[];
}

/** The file a drone joins with. It carries the Wi-Fi passphrase and the join
 *  token, and the station answers with it once: keep it out of state, caches,
 *  storage and logs. */
export interface JoinFile {
  v: number;
  ssid: string;
  psk: string;
  country: string;
  gs_device_id: string;
  gs_addr: string;
  /** The station's public key as hex, which the drone's join is sealed to. */
  gs_key: string;
  token: string;
  /** Unix seconds. */
  expires_at: number;
  max_uses: number;
}

export function getFleetMembers(signal?: AbortSignal): Promise<FleetMembers> {
  return apiFetch<FleetMembers>("/api/v1/ground-station/fleet/members", { signal });
}

/** The refusal of a selection that takes the controller off an armed drone. */
export const STICKS_IN_USE = "E_STICKS_IN_USE";

/** Have the station's own cockpit, controller and screens follow `deviceId`, or
 *  nobody. Without `confirm` it is refused with `STICKS_IN_USE` while the
 *  station's controller flies an armed drone. */
export function selectFleetDrone(deviceId: string | null, confirm = false): Promise<{ device_id: string | null }> {
  return apiFetch<{ device_id: string | null }>("/api/v1/ground-station/fleet/select", {
    method: "POST",
    body: { device_id: deviceId, confirm },
  });
}

export interface FleetFocus {
  device_id: string;
  /** Whether the drone sends full quality now. */
  granted: boolean;
  /** Why it does not, in words for the operator. */
  reason: string | null;
}

/** Ask for a drone's full quality for `ttlS` seconds; ask again before it ends. */
export function focusFleetDrone(deviceId: string, holder: string, ttlS: number, signal?: AbortSignal): Promise<FleetFocus> {
  return apiFetch<FleetFocus>("/api/v1/ground-station/fleet/focus", {
    method: "POST",
    body: { device_id: deviceId, holder, ttl_s: ttlS },
    signal,
  });
}

export function releaseFleetFocus(deviceId: string, holder: string): Promise<{ released: boolean }> {
  const query = new URLSearchParams({ device_id: deviceId, holder }).toString();
  return apiFetch<{ released: boolean }>(`/api/v1/ground-station/fleet/focus?${query}`, { method: "DELETE" });
}

export function getFleetInvite(signal?: AbortSignal): Promise<FleetInvite> {
  return apiFetch<FleetInvite>("/api/v1/ground-station/fleet/invite", { signal });
}

/** Mint a join file for `network`; any earlier one stops working. Without one the
 *  station takes the router while it is on, else the hotspot. */
export function mintJoinFile(network?: InviteNetwork): Promise<JoinFile> {
  return apiFetch<JoinFile>("/api/v1/ground-station/fleet/invite", { method: "POST", body: { network } });
}

export function revokeFleetInvite(): Promise<{ revoked: boolean }> {
  return apiFetch<{ revoked: boolean }>("/api/v1/ground-station/fleet/invite", { method: "DELETE" });
}
