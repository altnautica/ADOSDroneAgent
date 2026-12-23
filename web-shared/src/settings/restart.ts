// When a saved setting takes effect, in words that name the service, and what
// a set of saved settings still has to restart. Both come from the hints the
// config schema carries (`x-restart`, `x-reboot`, `x-upgrade`).

import { leafAt, type ConfigSchema } from "../config-schema";
import i18n from "../i18n";

/** The word for each service a setting can name. Services that do one job on
 *  different kinds of node share a word. */
export const SERVICE_KEY = {
  "ados-api": "settings.restart.service.api",
  "ados-batman": "settings.restart.service.mesh",
  "ados-clock": "settings.restart.service.clock",
  "ados-gnss": "settings.restart.service.gnss",
  "ados-kiosk": "settings.restart.service.kiosk",
  "ados-mavlink": "settings.restart.service.mavlink",
  "ados-pilot": "settings.restart.service.pilot",
  "ados-plugin-host": "settings.restart.service.extensions",
  "ados-uplink-router": "settings.restart.service.uplink",
  "ados-video": "settings.restart.service.video",
  "ados-vision": "settings.restart.service.vision",
  "ados-vision-rknn": "settings.restart.service.vision",
  "ados-wfb": "settings.restart.service.radio",
  "ados-wfb-rx": "settings.restart.service.radio",
  "ados-wfb-receiver": "settings.restart.service.mesh",
  "ados-wfb-relay": "settings.restart.service.mesh",
} as const;

const shortName = (unit: string) => unit.replace(/^ados-/, "").replace(/\.service$/, "");

/** The services as one phrase ("MAVLink and pilot"), and how many it names. */
export function serviceNames(units: readonly string[]): { count: number; names: string } {
  const words = new Set(
    units.map((u) => {
      const unit = `ados-${shortName(u)}`;
      return Object.hasOwn(SERVICE_KEY, unit) ? i18n.t(SERVICE_KEY[unit as keyof typeof SERVICE_KEY]) : shortName(u);
    }),
  );
  return { count: words.size, names: new Intl.ListFormat(i18n.language, { type: "conjunction" }).format(words) };
}

/** When a change at `key` applies, or null when it applies at once. */
export function restartNote(schema: ConfigSchema | null, key: string): string | null {
  const leaf = leafAt(schema, key);
  if (leaf?.upgrade) return i18n.t("settings.restart.markUpgrade");
  if (!leaf?.reboot) return null;
  return leaf.restart.length === 0 ? i18n.t("settings.restart.markNode") : i18n.t("settings.restart.mark", serviceNames(leaf.restart));
}

export interface RestartPlan {
  /** Services to restart, by the name the node lists them under. */
  units: readonly string[];
  /** A saved value no single service reads: the node itself has to restart. */
  node: boolean;
}

/** What applies the saved `keys`. A setting can name a service for each kind
 *  of node, so only those in `running` are kept (null: not known yet). An
 *  empty plan means nothing on this node waits. */
export function restartPlan(schema: ConfigSchema | null, keys: readonly string[], running: readonly string[] | null): RestartPlan {
  if (keys.length === 0) return { units: [], node: false };
  // Unread hints: only a restart of the node is sure to apply the change.
  if (!schema) return { units: [], node: true };
  const units = new Set<string>();
  let node = false;
  for (const key of keys) {
    const leaf = leafAt(schema, key);
    if (!leaf || leaf.upgrade || !leaf.reboot) continue;
    if (leaf.restart.length === 0) node = true;
    for (const unit of leaf.restart) {
      const listed = running === null ? unit : running.find((r) => shortName(r) === shortName(unit));
      if (listed !== undefined) units.add(listed);
    }
  }
  return { units: [...units], node };
}
