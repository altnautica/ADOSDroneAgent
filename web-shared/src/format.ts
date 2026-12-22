// Small display formatters shared by the agent web surfaces. Every one is
// null-safe: an absent reading renders an em-dash rather than a misleading
// zero (a surface never fabricates a value it lacks).

import { nodeNowMs } from "./node-clock";

const DASH = "—";

export function fmtDbm(v: number | null | undefined): string {
  return v == null ? DASH : `${Math.round(v)} dBm`;
}

export function fmtTemp(v: number | null | undefined): string {
  return v == null ? DASH : `${Math.round(v)}°C`;
}

export function fmtPct(v: number | null | undefined): string {
  return v == null ? DASH : `${Math.round(v)}%`;
}

/** A batman-adv transmit quality, which is always 0..255 (`batctl n` TQ), as a
 *  percentage of 255: a TQ of 90 is 35 %, not 90 %. */
export function fmtTq(tq: number | null | undefined): string {
  if (tq == null || !Number.isFinite(tq)) return DASH;
  return `${Math.round((Math.min(Math.max(tq, 0), 255) / 255) * 100)}%`;
}

export function fmtChannel(v: number | null | undefined): string {
  return v == null || v === 0 ? DASH : `ch${v}`;
}

export function fmtMbps(v: number | null | undefined): string {
  return v == null ? DASH : `${v.toFixed(1)} Mbps`;
}

/** A compass heading in degrees → "045°". Guards the MAVLink "unknown"
 *  sentinel (hdg 65535 → 655.35) and any out-of-range value. */
export function fmtHeading(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v) || v < 0 || v > 360) return DASH;
  return `${String(Math.round(v) % 360).padStart(3, "0")}°`;
}

/** Metres, rounded, with a "m" suffix. */
export function fmtMeters(v: number | null | undefined): string {
  return v == null || !Number.isFinite(v) ? DASH : `${Math.round(v)} m`;
}

/** A plain rounded integer, or a dash. Used for the tape readouts + sat count. */
export function fmtInt(v: number | null | undefined): string {
  return v == null || !Number.isFinite(v) ? DASH : `${Math.round(v)}`;
}

/** A GPS satellite count, guarding the "unknown" (255) sentinel. */
export function fmtSats(v: number | null | undefined): string {
  return v == null || !Number.isFinite(v) || v > 200 ? DASH : `${Math.round(v)}`;
}

/** A GPS fix-type code → a short label (MAVLink GPS_FIX_TYPE). An unknown code
 *  reads a dash rather than a fabricated fix quality. */
export function fmtGpsFix(v: number | null | undefined): string {
  switch (v) {
    case 0:
    case 1:
      return "No fix";
    case 2:
      return "2D";
    case 3:
      return "3D";
    case 4:
      return "DGPS";
    case 5:
      return "RTK flt";
    case 6:
      return "RTK fix";
    default:
      return DASH;
  }
}

/** Seconds → a compact "1d 2h", "3h 4m", "5m 6s" uptime string. */
export function fmtUptime(seconds: number | null | undefined): string {
  if (seconds == null || seconds < 0) return DASH;
  const s = Math.floor(seconds);
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  if (d > 0) return `${d}d ${h}h`;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${sec}s`;
  return `${sec}s`;
}

/** Elapsed seconds → "mm:ss", or "h:mm:ss" past an hour (REC and flight
 *  timers). */
export function fmtDuration(seconds: number | null | undefined): string {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) return DASH;
  const s = Math.floor(seconds);
  const h = Math.floor(s / 3600);
  const mm = String(Math.floor((s % 3600) / 60)).padStart(2, "0");
  const ss = String(s % 60).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

const EARTH_RADIUS_M = 6_371_000;
const toRad = (deg: number) => (deg * Math.PI) / 180;

/** Great-circle distance in metres between two lat/lon points (haversine). */
export function haversineM(lat1: number, lon1: number, lat2: number, lon2: number): number {
  const dLat = toRad(lat2 - lat1);
  const dLon = toRad(lon2 - lon1);
  const a =
    Math.sin(dLat / 2) ** 2 + Math.cos(toRad(lat1)) * Math.cos(toRad(lat2)) * Math.sin(dLon / 2) ** 2;
  return 2 * EARTH_RADIUS_M * Math.asin(Math.min(1, Math.sqrt(a)));
}

/** Initial bearing in degrees [0, 360) from point 1 to point 2. */
export function bearingDeg(lat1: number, lon1: number, lat2: number, lon2: number): number {
  const y = Math.sin(toRad(lon2 - lon1)) * Math.cos(toRad(lat2));
  const x =
    Math.cos(toRad(lat1)) * Math.sin(toRad(lat2)) -
    Math.sin(toRad(lat1)) * Math.cos(toRad(lat2)) * Math.cos(toRad(lon2 - lon1));
  return ((Math.atan2(y, x) * 180) / Math.PI + 360) % 360;
}

/** A bitrate in kbps → "850 kbps" / "4.2 Mbps". Zero or negative reads a dash
 *  (no stream), never "0 kbps". */
export function fmtBitrate(kbps: number | null | undefined): string {
  if (kbps == null || kbps <= 0) return DASH;
  if (kbps >= 1000) return `${(kbps / 1000).toFixed(1)} Mbps`;
  return `${kbps.toFixed(0)} kbps`;
}

/** A raw byte count → a human MB/GB string ("1.4 GB", "512 MB", "48 KB"). */
export function fmtBytes(v: number | null | undefined): string {
  if (v == null || !Number.isFinite(v) || v < 0) return DASH;
  if (v >= 1e9) return `${(v / 1e9).toFixed(1)} GB`;
  if (v >= 1e6) return `${(v / 1e6).toFixed(1)} MB`;
  if (v >= 1e3) return `${Math.round(v / 1e3)} KB`;
  return `${Math.round(v)} B`;
}

/** A number with a fixed count of decimals, or a dash. */
export function fmtNum(v: number | null | undefined, digits = 1): string {
  if (v == null || Number.isNaN(v)) return DASH;
  return v.toFixed(digits);
}

export function fmtVoltage(v: number | null | undefined): string {
  return v == null ? DASH : `${v.toFixed(2)} V`;
}

/** Compact relative time: "12s ago", "3m ago", "2h ago", "1d ago", from
 *  a time on the node's clock. */
export function fmtRelativeTime(timestampMs: number): string {
  const s = Math.floor(Math.max(0, nodeNowMs() - timestampMs) / 1000);
  if (s < 60) return `${s}s ago`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ago`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ago`;
  return `${Math.floor(h / 24)}d ago`;
}

export type Severity = "ok" | "warn" | "err" | "info" | "idle";

/** A service/stream state string → a display severity. */
export function severityFromState(state: string | null | undefined): Severity {
  if (!state) return "idle";
  const s = state.toLowerCase();
  if (s === "running" || s === "active" || s === "online" || s === "ok") return "ok";
  if (s === "degraded" || s === "warn" || s === "warning") return "warn";
  if (s === "failed" || s === "error" || s === "err" || s === "offline") return "err";
  if (s === "unknown" || s === "idle") return "idle";
  return "info";
}

const SEVERITY_CLASSES: Record<Severity, { text: string; dot: string; bg: string }> = {
  ok: { text: "text-ok", dot: "bg-ok", bg: "bg-ok/10" },
  warn: { text: "text-warn", dot: "bg-warn", bg: "bg-warn/10" },
  err: { text: "text-destructive", dot: "bg-destructive", bg: "bg-destructive/10" },
  info: { text: "text-info", dot: "bg-info", bg: "bg-info/10" },
  idle: { text: "text-muted-foreground", dot: "bg-muted-foreground", bg: "bg-muted/30" },
};

/** Tailwind classes for a severity's text, status dot and tinted background. */
export function severityClasses(sev: Severity): { text: string; dot: string; bg: string } {
  return SEVERITY_CLASSES[sev] ?? SEVERITY_CLASSES.idle;
}

export { DASH };
