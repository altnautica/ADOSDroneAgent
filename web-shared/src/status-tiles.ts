// The status-tile row (dashboard Home, cockpit System) as a pure function of
// the data it reads, so the tile rules (FC link, pairing) are unit-testable
// without React.

import { Cpu, Globe, KeyRound, Radio, Video, Wifi, type LucideIcon } from "lucide-react";

import i18n from "./i18n";

import { mspVariant } from "./api/fc-firmware";
import { summarizeHardware } from "./hardware-summary";
import { uplinkKindLabel, videoStateLabel } from "./state-labels";
import type { RemoteAccessSummary, SetupStatus } from "./agent-api.generated";
import { remoteSummaryView } from "./settings/remote-access";
import type { DashboardSnapshot } from "./api/types";
import { fmtBitrate, severityFromState, type Severity } from "./format";

export type TileId = "fc" | "hardware" | "video" | "network" | "remote" | "pairing";

/** What a tile shows, before it is placed in the row. */
interface TileBody {
  label: string;
  icon: LucideIcon;
  value: string;
  sub: string;
  severity: Severity;
  title?: string;
}

export interface Tile extends TileBody {
  id: TileId;
}

export interface TileInputs {
  snapshot: DashboardSnapshot | undefined;
  status: SetupStatus | undefined;
  /** Heartbeat (`/api/status`) FC identity. */
  fcVariant: string | null | undefined;
  fcReachable: boolean | null | undefined;
  /** Heartbeat (`/api/status`) remote-access summary. Undefined until read. */
  remote: RemoteAccessSummary | undefined;
  /** `/api/pairing/info`: whether a Mission Control owns the node. Undefined until read. */
  pairing: { paired: boolean } | undefined;
}

/** A tile whose source is not live: it claims nothing. */
function unknownTile(label: string, icon: LucideIcon): TileBody {
  return { label, icon, value: "—", sub: "—", severity: "idle" };
}

function fcTile(snap: DashboardSnapshot | undefined, fcVariant: TileInputs["fcVariant"], fcReachable: TileInputs["fcReachable"]): TileBody {
  if (!snap && fcVariant === undefined) return unknownTile(i18n.t("panels.tiles.mav"), Radio);
  const fcConnected = snap?.fc?.connected ?? false;
  const variant = mspVariant(fcVariant);
  // A Betaflight/iNav FC speaks MSP (no MAVLink heartbeat), so `fc.connected`
  // stays false. The tile is "linked" only while the agent reports the FC
  // reachable; the variant alone (which can outlive the transport) is sub-text.
  if (!fcConnected && variant) {
    const reachable = fcReachable === true;
    return {
      label: i18n.t("panels.tiles.fc"),
      icon: Radio,
      value: reachable ? i18n.t("panels.tiles.linked") : i18n.t("panels.tiles.off"),
      sub: variant === "betaflight" ? i18n.t("panels.tiles.betaflightMsp") : i18n.t("panels.tiles.inavMsp"),
      severity: reachable ? "ok" : "idle",
    };
  }
  const sats = snap?.fc?.gps?.satellites_visible ?? null;
  const hasFix = sats != null && sats > 0;
  return {
    label: i18n.t("panels.tiles.mav"),
    icon: Radio,
    value: hasFix ? String(sats) : fcConnected ? i18n.t("panels.tiles.linked") : i18n.t("panels.tiles.off"),
    sub: fcConnected ? (hasFix ? i18n.t("panels.tiles.sats") : i18n.t("panels.tiles.waitingForFix")) : i18n.t("panels.tiles.noFc"),
    severity: fcConnected ? "ok" : "idle",
  };
}

function hwTile(status: SetupStatus | undefined): TileBody {
  const items = status?.hardware_check?.items ?? [];
  const sum = summarizeHardware(items);
  const severity: Severity =
    items.length === 0
      ? "idle"
      : sum.worstState === "missing"
        ? "err"
        : sum.worstState === "warning" || sum.worstState === "checking"
          ? "warn"
          : "ok";
  const failing = items
    .filter((i) => i.required && i.state !== "ok")
    .map((i) => i.label)
    .join(", ");
  return {
    label: i18n.t("panels.tiles.hw"),
    icon: Cpu,
    value: items.length === 0 ? "—" : `${sum.requiredOk}/${sum.requiredTotal}`,
    sub: items.length === 0 ? i18n.t("panels.tiles.scanning") : failing || i18n.t("panels.tiles.allRequiredOk"),
    severity,
    title: failing ? i18n.t("panels.tiles.failingRequired", { failing }) : undefined,
  };
}

function pairTile(pairing: TileInputs["pairing"]): TileBody {
  const label = i18n.t("panels.tiles.pair");
  // Pairing state not live: claim nothing.
  if (pairing === undefined) return unknownTile(label, KeyRound);
  return pairing.paired
    ? { label, icon: KeyRound, value: i18n.t("panels.tiles.paired"), sub: i18n.t("panels.tiles.linked"), severity: "ok" }
    : { label, icon: KeyRound, value: "—", sub: i18n.t("panels.tiles.unpaired"), severity: "idle" };
}

/** REM: how the node is reached from off its own network. */
function remoteTile(remote: TileInputs["remote"]): TileBody {
  const label = i18n.t("panels.tiles.rem");
  const view = remoteSummaryView(remote);
  if (!view) return unknownTile(label, Globe);
  if (view.kind === "off") {
    return { label, icon: Globe, value: i18n.t("panels.tiles.off"), sub: i18n.t("panels.tiles.lanOnly"), severity: "idle" };
  }
  if (view.kind === "cloudflare") {
    return { label, icon: Globe, value: i18n.t("remoteAccess.cloudflare"), sub: i18n.t("panels.tiles.tunnel"), severity: "ok" };
  }
  const value = i18n.t("remoteAccess.tailscale.title");
  switch (view.state) {
    case "running":
      return {
        label,
        icon: Globe,
        value,
        sub: view.url ? i18n.t("panels.tiles.https") : i18n.t("panels.tiles.tailnetOnly"),
        severity: "ok",
        title: view.url ?? undefined,
      };
    case "waiting_approval":
      return { label, icon: Globe, value, sub: i18n.t("panels.tiles.awaitingApproval"), severity: "warn" };
    default:
      return { label, icon: Globe, value, sub: i18n.t("panels.tiles.notConnected"), severity: "idle" };
  }
}

export function buildTiles({ snapshot: s, status: cfg, fcVariant, fcReachable, remote, pairing }: TileInputs): Tile[] {
  const vState = s?.video?.state ?? "unknown";
  const vBitrate = s?.video?.bitrate_kbps ?? 0;
  const vid: TileBody = !s
    ? unknownTile(i18n.t("panels.tiles.vid"), Video)
    : {
    label: i18n.t("panels.tiles.vid"),
    icon: Video,
    // A pipeline that reads "ready" with nothing flowing has no stream; it
    // must not read as ready to watch.
    value: vBitrate > 0 ? fmtBitrate(vBitrate) : vState === "ready" ? i18n.t("panels.tiles.noStream") : videoStateLabel(vState),
    sub: vBitrate > 0 ? i18n.t("panels.tiles.live") : "—",
    severity: severityFromState(vState),
  };

  const uplink = cfg?.network?.uplink_kind ?? "—";
  const rssi = cfg?.network?.rssi_dbm ?? null;
  const net: TileBody = {
    label: i18n.t("panels.tiles.net"),
    icon: Wifi,
    value: typeof uplink === "string" && uplink !== "—" ? uplinkKindLabel(uplink) : "—",
    sub: rssi != null ? `${rssi} dBm` : uplink && uplink !== "—" ? i18n.t("panels.tiles.online") : "—",
    severity: uplink && uplink !== "—" ? "ok" : "idle",
  };

  return [
    { id: "fc", ...fcTile(s, fcVariant, fcReachable) },
    { id: "hardware", ...hwTile(cfg) },
    { id: "video", ...vid },
    { id: "network", ...net },
    { id: "remote", ...remoteTile(remote) },
    { id: "pairing", ...pairTile(pairing) },
  ];
}
