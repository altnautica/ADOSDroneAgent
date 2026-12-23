// Which pending reboot-gated changes a lighter restart can apply.

import { leafAt, type ConfigSchema } from "@ados/web-shared/config-schema.ts";

/** Whether a restart of the video service alone applies every pending change,
 *  by the units the config schema names for each. */
export function videoRestartApplies(schema: ConfigSchema | null, paths: readonly string[]): boolean {
  return (
    paths.length > 0 &&
    paths.every((p) => {
      const units = leafAt(schema, p)?.restart ?? [];
      return units.length === 1 && units[0] === "ados-video";
    })
  );
}
