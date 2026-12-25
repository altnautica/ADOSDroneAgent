// TypeScript types for the agent REST responses the dashboard consumes that
// have no generated type yet. The setup-status types are generated from the
// agent's response schemas into `@/shared/agent-api.generated`.

import type { CameraBlock } from "../settings/camera";
import type { RemoteAccessSummary } from "../agent-api.generated";
import type { PairRearm } from "../hud/status-pill";

export type Profile =
  | "drone"
  | "ground_station"
  | "workstation"
  | "compute"
  | "visor"
  | "auto"
  | "unknown";
export type GroundRole = "direct" | "relay" | "receiver";

// Operating-region / RF regulatory posture.
//   "unrestricted" — the radio brings up and transmits on the
//     configured channel without enforcing a jurisdiction. The
//     operator is responsible for local RF compliance.
//   "region" — pin a single operating region (ISO 3166-1 alpha-2)
//     and re-enable the strict regulatory gate + power clamp.
export type RegulatoryMode = "unrestricted" | "region";

// GET /api/config -> network.regulatory (absent -> treat as unrestricted).
// Setup status does not carry this block.
export interface RegulatoryInfo {
  mode?: RegulatoryMode;
  region?: string | null;
  ack_operator?: string | null;
  ack_at?: string | null;
}

// /api/v1/dashboard/snapshot (ados-control routes/dashboard.rs). Only these slices are
// sent; everything the snapshot does not measure lives on its own route.
export interface DashboardSnapshot {
  video: VideoSnapshot;
  fc: FcSnapshot;
  node: NodeSnapshot;
}

export interface VideoSnapshot {
  // Configured encoder settings (0 when unset).
  codec?: string;
  width?: number;
  height?: number;
  fps?: number;
  target_bitrate_kbps?: number | null;
  state: "running" | "ready" | "no_camera";
  /** Measured off the media server's byte counter; null until two readings of
   *  a live stream exist, never the configured target. */
  bitrate_kbps: number | null;
  glass_to_glass_ms: number | null;
}

export interface FcSnapshot {
  vehicle: string | null;
  vehicle_id?: number | null;
  firmware: string | null;
  firmware_id?: number | null;
  mode: string | null;
  /** Only what the heartbeat said: null until the FC has reported it. */
  armed: boolean | null;
  gps: { fix_type: number | null; satellites_visible: number | null; hdop: number | null };
  battery: { voltage: number | null; remaining: number | null };
  rc: number | null;
  fc_port: string | null;
  fc_baud: number | null;
  connected: boolean;
  last_heartbeat: string | null;
}

/** The node's identity in the snapshot. */
export interface NodeSnapshot {
  drone_id: string;
}

// /api/status (lightweight heartbeat used by the placeholder + sanity)
export interface AgentHeartbeat {
  version: string;
  uptime_seconds: number;
  board: { name?: string; tier?: number; ram_mb?: number };
  health: {
    cpu_percent: number;
    memory_percent: number;
    disk_percent: number;
    temperature: number | null;
  };
  fc_connected: boolean;
  fc_port?: string;
  fc_baud?: number;
  /** Canonical FC firmware family: "ardupilot" | "px4" | "betaflight" | "inav" | "unknown". */
  fcFirmware?: string;
  /** Detected FC firmware variant for MSP FCs: "betaflight" | "inav". */
  fcVariant?: string;
  /** An MSP FC's armed flag, read by the agent off a recent status reply to a
   *  poller on the MSP proxy; null when none was read lately (unknown). */
  fcMspArmed?: boolean | null;
  /** Tailscale and Cloudflare tunnel state, in one line each. */
  remote_access?: RemoteAccessSummary;
  /** Short link hint: "none" | "no_heartbeat" | "msp_detected". */
  fcLinkHint?: string;
  /** Honest FC reachability: MAVLink alive, or a serial FC identified over MSP.
   *  An MSP FC (Betaflight/iNav) never emits a MAVLink heartbeat, so `fc_connected`
   *  stays false while `fcReachable` is true. */
  fcReachable?: boolean;
  /** Whether the board has an inference accelerator, and its rated TOPS. */
  hasAccelerator?: boolean;
  npuTops?: number;
}

// /api/v1/network/client/* — Wi-Fi client surface
export interface WifiNetwork {
  ssid: string;
  bssid: string;
  signal: number;
  security: string;
  in_use: boolean;
}

export interface WifiSavedConnection {
  name: string;
  type: string;
  device: string | null;
  autoconnect: boolean;
}

export interface WifiStatus {
  connected: boolean;
  ssid: string | null;
  bssid: string;
  signal: number | null;
  ip: string | null;
  gateway: string | null;
  security: string | null;
}

export interface WifiJoinResult {
  joined: boolean;
  ip: string | null;
  gateway: string | null;
  error: string | null;
}

export interface WifiLeaveResult {
  left: boolean;
  previous_ssid: string | null;
}

export interface WifiForgetResult {
  forgot: boolean;
  name: string;
  error: string | null;
}

// /api/wfb — live WFB-tx / WFB-rx runtime state
export interface WfbStatus {
  /** A `RadioLinkState` word. Every live reading below is null while it is
   *  `stale`: the radio service stopped reporting. */
  state: string;
  interface: string;
  /** The configured home channel. */
  channel: number;
  /** The live interface channel; null until the radio reports one. */
  actual_channel: number | null;
  frequency_mhz: number | null;
  bandwidth_mhz: number | null;
  adapter: {
    driver: string;
    chipset: string;
    supports_monitor: boolean;
  };
  rssi_dbm: number | null;
  noise_dbm: number | null;
  snr_db: number | null;
  packets_received: number | null;
  packets_lost: number | null;
  loss_percent: number | null;
  fec_recovered: number | null;
  fec_failed: number | null;
  bitrate_kbps: number | null;
  restart_count: number;
  samples: number;
  tx_power_dbm: number;
  tx_power_max_dbm: number;
  topology: string;
  mcs_index: number | null;
  regulatory_domain: string;
  rssi_min?: number | null;
  rssi_max?: number | null;
  profile?: string;
  bitrate_mbps?: number | null;
  /** The auto-pair re-arm this key last took (cause, running window); null
   *  when it was never re-armed or the rig holds no key. */
  pair_rearm?: PairRearm | null;
  /** The radio path: `kernel` (monitor mode) or `userspace` (the radio driver
   *  daemon); null before an adapter scan ran. */
  backend?: string | null;
  /** The userspace radio driver's version. */
  radiod_version?: string | null;
  /** The radio's own measure of its last channel change, microseconds. */
  hop_us_last?: number | null;
  /** The agent's one-word diagnosis of the link. */
  link_diag?: string | null;
  /** Frames heard and frames that failed to decrypt, per second. */
  packets_all?: number | null;
  decrypt_errors?: number | null;
  /** Packets a ground station's receiver passed on to its video pipeline. */
  fanout_forwarded?: number | null;
  rx_silent_seconds?: number | null;
  adapter_chipset?: string | null;
  adapter_injection_ok?: boolean | null;
}

// Loose shape — the agent returns a Pydantic dump with secrets redacted.
// We only consume the agent slice for log level and a couple of advanced
// fields. Everything else is opaque pass-through and ignored.
export interface AgentConfig {
  agent?: {
    name?: string;
    profile?: string;
    // Injected by GET /api/config from the /etc/ados/board_override file the
    // HAL detector reads; empty string = auto-detect.
    board_override?: string;
  };
  logging?: {
    level?: string;
  };
  mavlink?: {
    source?: "auto" | "serial" | "udp" | "tcp";
    serial_port?: string;
    baud_rate?: number;
    system_id?: number;
    component_id?: number;
    ws_proxy_enforce_auth?: boolean;
    endpoints?: Array<{
      type?: string;
      host?: string;
      port?: number;
      enabled?: boolean;
    }>;
  };
  ground_station?: {
    role?: string;
  };
  network?: {
    hotspot?: { enabled?: boolean };
    mac_pin?: { enabled?: boolean; apply_live_allowed?: boolean };
    wifi_selfheal?: {
      enabled?: boolean;
      fail_threshold?: number;
      cooldown_s?: number;
    };
    regulatory?: RegulatoryInfo;
  };
  video?: {
    usb_recovery?: {
      enabled?: boolean;
      allow_ppps?: boolean;
      cold_boot_enum_aid?: boolean;
    };
    camera?: CameraBlock;
    wfb?: {
      fleet_id?: number;
      fleet_slot?: number;
      band?: string;
      auto_hop_enabled?: boolean;
    };
  };
  // GET /api/config redacts secrets: api_key comes back as the "***" sentinel
  // when set, "" when unset. The dashboard only reads the set/unset state.
  security?: {
    hmac_enabled?: boolean;
    setup_token_required?: boolean;
    api?: {
      api_key?: string;
      cors_enabled?: boolean;
    };
  };
  discovery?: {
    mdns_enabled?: boolean;
  };
  vision?: {
    enabled?: boolean;
    backend?: string;
    // Least confidence kept on the crop around a designated subject; a
    // whole-frame pass keeps those at `whole_frame_conf` and up.
    confidence_threshold?: number;
    whole_frame_conf?: number;
    models_dir?: string;
    models_cache_max_mb?: number;
    // Detection runs on a camera only while a consumer holds a lease on it
    // (`on_demand`), or on every captured camera (`always`).
    detection_demand?: string;
    designate_hold_s?: number;
    decode_threads?: number;
    max_box_area_frac?: number;
    // Null until a detector model is selected.
    detector?: {
      model_id?: string;
      rate_hz?: number | null;
      threads?: number;
    } | null;
    // The depth model behind the depth and surfaces layers; every key is
    // optional (an absent rate is 2 Hz on the CPU, 5 Hz on an accelerator).
    depth?: {
      enabled?: boolean;
      model_id?: string;
      model_path?: string | null;
      rate_hz?: number | null;
      threads?: number;
    };
  };
  swarm?: {
    enabled?: boolean;
    mode?: "hold" | "flocking" | "formation";
    experimental_motion?: boolean;
    default_formation?: "line" | "column" | "wedge" | "grid" | "circle";
    default_spacing?: number;
    return_heights?: { base_m?: number; step_m?: number; max_m?: number };
  };
  // Battery health engine thresholds. Integers only: voltages in mV, the
  // temperature-rise rate in 0.1 °C/s. Read on the Battery settings page.
  battery?: {
    enabled?: boolean;
    low_cell_mv?: number;
    critical_cell_mv?: number;
    cell_divergence_mv?: number;
    voltage_drop_mv_per_s?: number;
    temp_spike_dc_per_s?: number;
    predictive_window_s?: number;
    reserve_percent?: number;
  };
  [key: string]: unknown;
}
