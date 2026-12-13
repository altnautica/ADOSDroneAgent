// The radio path a WFB status reports, in the operator's language.

import type { TFunction } from "i18next";

import type { WfbStatus } from "./api/types.ts";

/** The radio path on one line: the kernel driver, or the userspace driver
 *  with its version and last retune. Null before the radio reports it. */
export function radioPathLabel(
  t: TFunction,
  w: Pick<WfbStatus, "backend" | "radiod_version" | "hop_us_last"> | null | undefined,
): string | null {
  if (!w?.backend) return null;
  if (w.backend !== "userspace") return t("wfb.radioPath.kernel");
  const base = t("wfb.radioPath.userspace", { version: w.radiod_version ?? "" }).trim();
  return typeof w.hop_us_last === "number"
    ? `${base} · ${t("wfb.radioPath.retune", { ms: (w.hop_us_last / 1000).toFixed(1) })}`
    : base;
}
