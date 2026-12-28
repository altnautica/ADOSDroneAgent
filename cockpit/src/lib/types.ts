// Shared cockpit types. The status shapes mirror the agent's native
// `GET /api/v1/ground-station/status` composite (crates/ados-control) so the
// panel can never disagree with the on-board TFT/OLED. Fields the agent may
// send as null are typed nullable; unknown extras are tolerated.

import type { ServoPortReading } from "@ados/web-shared/telemetry/channels.ts";
import type { UplinkWire } from "@ados/web-shared/api/uplink-handover.ts";
import type { PairRearm, RadioFleetApply } from "@ados/web-shared/hud/status-pill.ts";

/** The WFB radio link view (the `link` block of the GS status composite). */
export interface LinkView {
  rssi_dbm: number | null;
  bitrate_mbps?: number | null;
  bitrate_kbps: number | null;
  fec_recovered: number;
  fec_lost?: number;
  fec_failed: number;
  channel: number | null;
  snr_db: number | null;
  noise_dbm: number | null;
  packets_received: number;
  packets_lost: number;
  loss_percent: number | null;
  tx_power_dbm: number | null;
  /** e.g. "connected" | "connecting" | "degraded" | "rf_unverified". */
  state: string;
  /** The one-glance link diagnosis the agent derives from its decode counters
   *  ("healthy" | "searching" | "deaf" | "no_peer" | "mis_keyed" | "jammed"). Null until the
   *  agent classifies the link; absent on older agents. */
  link_diag?: string | null;
  /** Every frame captured off-air BEFORE decrypt (0 = a deaf radio, no RF). */
  packets_all?: number | null;
  /** Decrypt / session failures (wrong key or wrong link_id / channel_id). */
  decrypt_errors?: number | null;
  /** The auto-pair re-arm this ground station's key last took (cause, running
   *  window); null when it was never re-armed. Absent on older agents. */
  pair_rearm?: PairRearm | null;
}

/** The distributed-RX role block. */
export interface RoleBlock {
  current: string;
  configured: string;
  supported: string[];
  mesh_capable: boolean;
}

/** The uplink / AP network view. */
export interface NetworkView {
  ap_ssid: string | null;
  ap_ip: string | null;
  usb_ip: string | null;
  uplink_type: string | null;
  /** Null when the node does not report reachability (a drone composes its
   *  status without an uplink probe): unknown, never "unreachable". */
  uplink_reachable: boolean | null;
}

/** Box health snapshot. */
export interface SystemView {
  cpu_pct: number | null;
  ram_used_mb: number | null;
  ram_total_mb: number | null;
  temp_c: number | null;
  uptime_seconds: number | null;
  agent_version: string | null;
  /** On-board storage used, percent; null when the node does not report it. */
  disk_pct?: number | null;
}

/** The identity of the paired drone, when one is paired. */
export interface PairedDrone {
  /** This station's radio is ready and no drone has its key yet. */
  awaiting_drone?: boolean;
  device_id: string | null;
  key_fingerprint: string | null;
  fc_mode: string | null;
  battery_pct: number | null;
  gps_sats: number | null;
}

/** The self-healing mesh block. */
export interface MeshView {
  up: boolean;
  peer_count: number;
  selected_gateway: string | null;
  partition: boolean;
  mesh_id: string | null;
}

/** The full composite from `GET /api/v1/ground-station/status`. */
export interface GsStatus {
  profile: string;
  /** This node's own MAVLink FC link, the field `POST /api/command` gates on:
   *  from `/api/status/full` on a drone, from `/api/status` on a ground station
   *  (the composite itself does not report it). */
  fc_connected?: boolean;
  /** How the FC is configured (`mavlink` / `msp`), from `/api/status/full` on
   *  a drone or visor; null or absent while not identified. */
  fc_family?: "mavlink" | "msp" | null;
  /** Where detections come from (`local` / `offload` / `hybrid`), or `none`
   *  when the board declares no vision path; absent when not reported. */
  perception_tier?: string | null;
  /** Whether this node's vision engine (`ados-vision`) is running, from the
   *  `/api/status/full` services list: it detects on a board whose profile
   *  declares no vision path when the operator configured a backend. Null when
   *  not reported (a ground station, an older agent). */
  vision_engine?: boolean | null;
  /** Seconds since the FC's last heartbeat (a drone's own link). */
  heartbeat_age_s?: number | null;
  paired_drone: PairedDrone;
  link: LinkView;
  /** Connected GCS clients and the pilot-in-command, or null when the node
   *  does not report them (a drone). */
  gcs: { clients: unknown[]; pic_id: string | null } | null;
  network: NetworkView;
  system: SystemView;
  recording: boolean;
  video: {
    recording: boolean;
    recording_filename: string | null;
    /** ISO stamp the current recording started, when the agent reports it. */
    recording_started_at?: string | null;
    state?: string | null;
    streams?: StatusStream[];
  };
  role: RoleBlock;
  mesh: MeshView;
  /** Which ground transmits to the fleet (ground station only): this box, or
   *  a phone holding the uplink. Null while the radio service is not
   *  reporting; absent on a drone and on older agents. */
  uplink?: UplinkWire | null;
  /** A fleet slot delivered to this drone and the radio restart it is owed
   *  (`radioFleetApply` on `/api/status/full`); absent on a ground station. */
  radioFleetApply?: RadioFleetApply | null;
}

/** One concurrent video leg from `/api/status/full` `video.streams[]`. */
export interface StatusStream {
  id: string;
  role?: string;
  codec?: string;
  whepUrl?: string;
  hls?: string;
  live?: boolean | null;
}

/** One battery pack from `GET /api/v1/battery`. */
export interface BatteryPack {
  id: number;
  stale: boolean;
  cells_plausible?: boolean | null;
  voltage_v?: number | null;
  remaining_pct?: number | null;
  prediction?: {
    state?: string | null;
    /** Seconds until the pack reaches the reserve threshold. */
    eta_s?: number | null;
  } | null;
  anomalies?: { rule: string; severity: string; cleared_at_ms?: number | null }[];
}

/** The battery engine read model (`GET /api/v1/battery`). */
export interface BatteryHealth {
  enabled: boolean;
  stale: boolean;
  updated_at_ms: number;
  thresholds?: { reserve_percent?: number | null } | null;
  packs: BatteryPack[];
}

/** A physical front-panel button event, forwarded verbatim from the agent's
 *  `ados-pic` button fanout over `/ws/buttons`. `kind` is the short/long/cancel
 *  classification; `action` is the press/hold/release phase. The cockpit owns
 *  the mapping from these to menu navigation. */
export interface ButtonEvent {
  button: string;
  /* The stable friendly id (b1..b4) the binding table keys on; added to the
   * wire by the emitter so the binding no longer needs to guess from the raw
   * BCM pin. */
  label?: string;
  kind?: string;
  action?: string;
  timestamp_ms?: number;
}

/** The paired drone's live vehicle state — the shape of `GET /api/telemetry`
 *  (the MAVLink router's `to_wire` snapshot the laptop dashboard also consumes).
 *  On a ground station this is the drone's state received over the radio link
 *  and republished locally. Every leaf is nullable; the endpoint returns `{}`
 *  when no vehicle has been heard, so all blocks are optional. Attitude angles
 *  are RADIANS (raw MAVLink ATTITUDE); position/velocity are metres and m/s;
 *  heading is degrees; `battery.remaining` is a percentage. A reading the FC
 *  has not reported is `null`, never a sentinel. */
export interface VehicleAttitude {
  roll: number | null;
  pitch: number | null;
  yaw: number | null;
}

export interface VehiclePosition {
  lat: number | null;
  lon: number | null;
  alt_msl: number | null;
  alt_rel: number | null;
  heading: number | null;
}

export interface VehicleVelocity {
  vx: number | null;
  vy: number | null;
  vz: number | null;
  groundspeed: number | null;
  airspeed: number | null;
  climb: number | null;
}

export interface VehicleBattery {
  voltage: number | null;
  current: number | null;
  remaining: number | null;
  temperature: number | null;
}

export interface VehicleGps {
  fix_type: number | null;
  satellites: number | null;
  eph: number | null;
  epv: number | null;
}

export interface VehicleState {
  mav_type?: number | null;
  autopilot?: number | null;
  /** Throttle percentage from `VFR_HUD`, when reported. */
  throttle?: number | null;
  /** Milliseconds since the last decoded position, null when none ever. */
  position_age_ms?: number | null;
  armed?: boolean;
  mode?: string | null;
  /** HEARTBEAT `system_status` (MAV_STATE); 5 CRITICAL and 6 EMERGENCY
   *  read as a flight-controller failsafe. Absent from an agent that does not
   *  report it. */
  system_status?: number | null;
  /** MAVLink `EXTENDED_SYS_STATE` landed state while the flight controller
   *  reports it; absent (or null) with the FC link down. */
  landed_state?: "undefined" | "on_ground" | "in_air" | "takeoff" | "landing" | null;
  position?: VehiclePosition;
  velocity?: VehicleVelocity;
  attitude?: VehicleAttitude;
  battery?: VehicleBattery;
  gps?: VehicleGps;
  /** RC input pulse widths (µs), channel 1 first; 0 is an absent channel. */
  rc?: { channels?: number[]; rssi?: number | null };
  /** Servo and motor outputs, one entry per port; empty until the flight
   *  controller reports them, absent on a relayed vehicle. */
  servo_outputs?: ServoPortReading[];
  /** Distance to home in metres, worked out by the agent from the flight
   *  controller's home; absent without one, or without a fresh position. */
  home_distance?: number | null;
  /** Surround obstacle ranging (MAVLink OBSTACLE_DISTANCE) when the agent's
   *  sensor stack surfaces a proximity sensor onto the snapshot. Absent on the
   *  base wire today; the radar reads it tolerantly and paints sectors only when
   *  real ranges are present (65535 = no reading for a sector). Distances are in
   *  centimetres, one per `increment` degrees from `angle_offset`. */
  obstacle?: {
    distances_cm?: number[] | null;
    increment_deg?: number | null;
    angle_offset_deg?: number | null;
  } | null;
  /** ISO 8601 stamp of the last message / heartbeat received. On-box the panel
   *  shares the agent's clock, so these gate attitude freshness reliably. */
  last_update?: string;
  last_heartbeat?: string;
  /** Where the vehicle readings above came from.
   *
   *  Absent means a directly attached flight controller — the ordinary drone
   *  case, and the reason the field is optional rather than always stamped.
   *  `"relayed"` means this node decoded another aircraft's MAVLink off the
   *  radio: the readings are real, but the vehicle is not attached here, so
   *  commands do not go to it from this node. */
  telemetry_source?: "relayed";
  /** Provenance for a relayed reading, present whenever `telemetry_source` is
   *  `"relayed"` — including when the lane has gone stale and the vehicle
   *  fields above are therefore absent. A known-but-quiet aircraft and no
   *  aircraft at all are different states, and this is what separates them. */
  relayed_link?: {
    /** Whether the agent considers the reading recent enough to act on. When
     *  false the vehicle blocks above are withheld by the agent. */
    fresh?: boolean;
    age_s?: number | null;
    stale_after_s?: number | null;
    system_id?: number | null;
    frames_decoded?: number | null;
    frames_undecodable?: number | null;
  } | null;
  /** The last EKF_STATUS_REPORT `flags` and its age when the snapshot was
   *  taken; null until the FC sent one (PX4 never does). */
  ekf?: { flags: number; age_ms: number } | null;
  /** The FC's HOME_POSITION (degE7, and its NED offset from the EKF
   *  origin); absent until the FC reported one. */
  home?: { lat_e7?: number | null; lon_e7?: number | null; local_ned?: number[] | null } | null;
  /** The last LOCAL_POSITION_NED (metres, m/s) and its age; null until the FC
   *  sent one. With no GNSS this is the only position the FC has. */
  local_position?: {
    x: number;
    y: number;
    z: number;
    vx: number;
    vy: number;
    vz: number;
    age_ms: number;
  } | null;
  /** The flight controller's PreArm/Arm STATUSTEXT from the last 10 s,
   *  oldest first; empty when none. Absent while the FC link is down. */
  prearm?: string[];
  /** The mission state and the mirror summary (`state`, `seq`, `total`,
   *  `id`), null until the mission mirror has run. */
  mission?: Record<string, unknown> | null;
}

/** One entry of the `GET /api/video/roster` reconciled camera list. Only the
 *  fields the Feed's multi-stream tabs need; unknown extras are tolerated. A
 *  ground station serves an empty roster (it has no onboard camera), so the
 *  tabs never appear there. */
export interface RosterCamera {
  id: string;
  label?: string;
  name?: string;
  role?: string;
  live?: boolean;
  /** Per-leg WHEP endpoint, when the agent advertises one. The primary leg is
   *  reached through the fixed `/whep` proxy. */
  whep_url?: string;
  /** Per-leg HLS endpoint (relative, e.g. `/hls/<id>/index.m3u8`), when the
   *  agent advertises one. Absent for single-stream nodes. */
  hls_url?: string;
  /** Whether a declared camera has a valid field of view and a mount pitch;
   *  without both the drone has no range from its picture. Absent when
   *  unknown. */
  calibrated?: boolean;
}

/** The agent config is a nested JSON object (`GET /api/config`, sanitized
 *  Pydantic model_dump). The Settings tree renders it in a later stage. */
export type ConfigValue =
  | string
  | number
  | boolean
  | null
  | ConfigValue[]
  | { [key: string]: ConfigValue };

export type AgentConfig = { [key: string]: ConfigValue };
