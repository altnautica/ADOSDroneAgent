// The MAVLink settings page model. Every key here can drop the flight
// controller link, so each change is held behind a guarded button. The agent
// owns the armed interlock: it refuses a link key while armed (409 E_ARMED),
// and the page asks the operator before repeating the write with `force`. The
// page only shows the arm state (from `GET /api/telemetry`) as a banner.

import { putConfigChecked, type ConfigWriteResult } from "../api/apply-actions";
import { withinBound, type NumberBound } from "../config-schema";
import { withArmedRetry } from "../api/armed-retry";

export const MAVLINK_SOURCES = ["auto", "serial", "udp", "tcp"] as const;
export type MavlinkSource = (typeof MAVLINK_SOURCES)[number];

export const SOURCE_LABEL = {
  auto: { labelKey: "settings.mavlink.sourceAutoLabel", descriptionKey: "settings.mavlink.sourceAutoDescription" },
  serial: { labelKey: "settings.mavlink.sourceSerialLabel", descriptionKey: "settings.mavlink.sourceSerialDescription" },
  udp: { labelKey: "settings.mavlink.sourceUdpLabel", descriptionKey: "settings.mavlink.sourceUdpDescription" },
  tcp: { labelKey: "settings.mavlink.sourceTcpLabel", descriptionKey: "settings.mavlink.sourceTcpDescription" },
} as const satisfies Record<MavlinkSource, { labelKey: string; descriptionKey: string }>;

export const MAVLINK_KEYS = {
  source: "mavlink.source",
  serialPort: "mavlink.serial_port",
  baudRate: "mavlink.baud_rate",
  systemId: "mavlink.system_id",
  componentId: "mavlink.component_id",
} as const;

/** How often the page re-reads the armed state. */
export const ARMED_POLL_MS = 1000;

// Example endpoint values, not copy.
export const NETWORK_TARGET_EXAMPLE = "udp:127.0.0.1:14550";
export const SERIAL_PORT_EXAMPLE = "/dev/ttyACM0";

/** The standard flight-controller serial rates offered in the picker. */
export const BAUD_RATES = [9600, 19200, 38400, 57600, 115200, 230400, 460800, 500000, 921600, 1500000] as const;

export function toSource(v: unknown): MavlinkSource {
  return (MAVLINK_SOURCES as readonly unknown[]).includes(v) ? (v as MavlinkSource) : "auto";
}

/** Which transport fields apply for a source: auto probes on its own, a
 *  network source takes its target in the port field and has no baud. */
export function transportFields(source: MavlinkSource): { isNetwork: boolean; targetEnabled: boolean; baudEnabled: boolean } {
  const isNetwork = source === "udp" || source === "tcp";
  return { isNetwork, targetEnabled: source !== "auto", baudEnabled: source === "serial" };
}

/** The baud picker's options: the standard rates plus the stored rate when it
 *  is a non-standard one the config model accepts (`mavlink.baud_rate`'s
 *  schema bound), ascending. */
export function baudOptions(current: number | null | undefined, bound: NumberBound | undefined): string[] {
  const set = new Set<number>(BAUD_RATES);
  if (current != null && current > 0 && withinBound(bound, current)) set.add(current);
  return [...set].sort((a, b) => a - b).map(String);
}

/** The vehicle's arm state from the live read: true or false when the agent
 *  reports it, null while it is unknown (no read yet, or the read failed). */
export function armedFrom(telemetry: { armed?: boolean | null } | null, stale: boolean): boolean | null {
  if (telemetry == null || stale) return null;
  return telemetry.armed === true;
}

export type MavlinkBanner = "none" | "armed" | "unknown";

/** The arm-state banner the page shows. It never blocks a change: the agent
 *  decides, and an armed refusal goes to the operator. */
export function mavlinkBanner(armed: boolean | null): MavlinkBanner {
  if (armed === null) return "unknown";
  return armed ? "armed" : "none";
}

/** Write one MAVLink leaf; on the agent's armed refusal ask `confirm` and,
 *  only on a yes, repeat the write with `force`. */
export function writeMavlinkLeaf(
  key: string,
  value: string,
  confirm: (msg: string) => Promise<boolean>,
  put: typeof putConfigChecked = putConfigChecked,
): Promise<ConfigWriteResult> {
  return withArmedRetry((force) => put(key, value, force ? { force } : {}), confirm);
}

export interface MavlinkEndpoint {
  type?: string;
  host?: string;
  port?: number;
  enabled?: boolean;
}

const ENDPOINT_WORD: Readonly<Record<string, string>> = { websocket: "WebSocket", tcp: "TCP", udp: "UDP" };

/** An endpoint's protocol as it is written, or null when it names none. */
export function endpointType(ep: MavlinkEndpoint): string | null {
  if (!ep.type) return null;
  return Object.hasOwn(ENDPOINT_WORD, ep.type) ? ENDPOINT_WORD[ep.type] : ep.type;
}

/** One advertised endpoint as `host:port`, with the disabled suffix. */
export function endpointValue(ep: MavlinkEndpoint, disabledSuffix: string): string {
  return `${ep.host ?? "0.0.0.0"}:${ep.port ?? "?"}${ep.enabled === false ? disabledSuffix : ""}`;
}
