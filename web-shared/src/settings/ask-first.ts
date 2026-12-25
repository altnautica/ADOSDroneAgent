// What to ask before a config key takes a value that can cut a link, open the
// node up or move the aircraft. Kept per key, so a setting asks the same
// question wherever it is offered: its own page, or the list of all settings.

import i18n from "../i18n";
import { SOURCE_LABEL, toSource } from "./mavlink";

export interface Question {
  title: string;
  body: string;
  /** The button that goes ahead; absent for the plain "Confirm". */
  action?: string;
}

const t = i18n.t.bind(i18n);

/** Asked for a new value, by the value where it matters. */
const ON_CHANGE: Readonly<Record<string, (next: string) => Question | null>> = {
  "video.wfb.fleet_id": () => ({
    title: t("settings.radio.fleetIdConfirmTitle"),
    body: t("settings.radio.fleetIdConfirmBody"),
    action: t("settings.radio.fleetIdConfirm"),
  }),
  "video.wfb.band": () => ({
    title: t("settings.radio.bandConfirmTitle"),
    body: t("settings.radio.bandConfirmBody"),
    action: t("settings.radio.bandConfirm"),
  }),
  "mavlink.source": (next) => ({
    title: t("settings.mavlink.sourceConfirmTitle"),
    body: t("settings.mavlink.sourceConfirmBody", { source: t(SOURCE_LABEL[toSource(next)].labelKey) }),
  }),
  // Holding moves nothing, so it is never questioned.
  "swarm.mode": (next) =>
    next === "hold"
      ? null
      : {
          title: t("settingsMore.swarm.mode.confirmTitle"),
          body: t("settingsMore.swarm.mode.confirmBody"),
          action: t("settingsMore.swarm.mode.confirmAction"),
        },
  "swarm.separation.radius_m": separation,
  "swarm.separation.hard_m": separation,
  "agent.profile": profile,
  "ground_station.role": profile,
};

/** Asked when a switch is turned on. */
const ON_ENABLE: Readonly<Record<string, () => Question>> = {
  "swarm.enabled": () => ({ title: t("settingsMore.swarm.enableTitle"), body: t("settingsMore.swarm.enableBody") }),
  "network.mac_pin.apply_live_allowed": () => ({
    title: t("settingsMore.macPin.liveRetagConfirmTitle"),
    body: t("settingsMore.macPin.liveRetagConfirmBody"),
  }),
  "video.usb_recovery.allow_ppps": () => ({
    title: t("settingsMore.selfHeal.pppsConfirmTitle"),
    body: t("settingsMore.selfHeal.pppsConfirmBody"),
  }),
  "mavlink.ws_proxy_enforce_auth": () => ({
    title: t("settingsMore.security.wsEnforceConfirmTitle"),
    body: t("settingsMore.security.wsEnforceConfirmBody"),
  }),
  "security.hmac_enabled": () => ({ title: t("settingsMore.security.hmacOnTitle"), body: t("settingsMore.security.hmacOnBody") }),
  "security.setup_token_required": () => ({
    title: t("settingsMore.security.setupTokenOnTitle"),
    body: t("settingsMore.security.setupTokenOnBody"),
  }),
  "mcp.token_accept_enabled": () => ({ title: t("settingsMore.mcp.acceptOnTitle"), body: t("settingsMore.mcp.acceptOnBody") }),
  "ground_station.kiosk.enabled": () => ({ title: t("io.display.onTitle"), body: t("io.display.onBody") }),
};

/** Asked when a switch is turned off. */
const ON_DISABLE: Readonly<Record<string, () => Question>> = {
  "mavlink.ws_proxy_enforce_auth": () => ({
    title: t("settingsMore.security.wsDisableTitle"),
    body: t("settingsMore.security.wsDisableBody"),
  }),
  "security.hmac_enabled": () => ({ title: t("settingsMore.security.hmacOffTitle"), body: t("settingsMore.security.hmacOffBody") }),
  "security.setup_token_required": () => ({
    title: t("settingsMore.security.setupTokenOffTitle"),
    body: t("settingsMore.security.setupTokenOffBody"),
  }),
  "discovery.mdns_enabled": () => ({
    title: t("settingsMore.discovery.offTitle"),
    body: t("settingsMore.discovery.offBody"),
  }),
  "network.hotspot.enabled": () => ({ title: t("settings.network.disableTitle"), body: t("settings.network.disableBody") }),
  "ground_station.kiosk.enabled": () => ({ title: t("io.display.offTitle"), body: t("io.display.offBody") }),
};

function separation(): Question {
  return {
    title: t("settingsMore.swarm.separation.confirmTitle"),
    body: t("settingsMore.swarm.separation.confirmBody"),
    action: t("settingsMore.swarm.separation.confirmAction"),
  };
}

function profile(): Question {
  return { title: t("settings.profile.confirmTitle"), body: t("settings.profile.confirmSwitch") };
}

const pick = <V>(table: Readonly<Record<string, V>>, key: string): V | null => (Object.hasOwn(table, key) ? table[key] : null);

/** The question to ask before `key` is set to `next`, or null to write at
 *  once. */
export function askFirst(key: string, next: string | number | boolean): Question | null {
  const value = String(next);
  const change = pick(ON_CHANGE, key);
  if (change) return change(value);
  return (value === "true" ? pick(ON_ENABLE, key) : value === "false" ? pick(ON_DISABLE, key) : null)?.() ?? null;
}
