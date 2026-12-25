import type { BadgeVariant } from "@/components/ui/badge";
import type { RadioLinkState } from "@ados/web-shared/agent-api.generated.ts";
import { wfbStateLabel } from "@ados/web-shared/state-labels.ts";

const VARIANT: Record<RadioLinkState, BadgeVariant> = {
  connected: "success",
  connecting: "info",
  searching: "info",
  binding: "info",
  auto_pairing: "info",
  degraded: "warning",
  rf_unverified: "warning",
  disconnected: "warning",
  blocked_unpaired: "warning",
  no_injection: "warning",
  reg_blocked: "warning",
  no_adapter: "warning",
  stale: "warning",
  unpaired: "neutral",
  absent: "neutral",
};

/** The WFB state badge, labelled through `wfbStateLabel`; null while the agent
 *  has not answered. `stale` also dims the panel's values (`wfbStale`). */
export function wfbStateBadge(state: string): { label: string; variant: BadgeVariant } | null {
  if (!state || state === "unknown") return null;
  return { label: wfbStateLabel(state), variant: VARIANT[state as RadioLinkState] ?? "neutral" };
}

/** Whether there is no radio to describe: nothing reported one, or the scan
 *  found no usable adapter. */
export function wfbAdapterMissing(state: string): boolean {
  return state === "absent" || state === "no_adapter";
}

/** Values from a stale link read are dimmed and toned neutral. */
export function wfbStale(state: string): boolean {
  return state === "stale";
}

/** Verdicts under which this radio decoded nothing. */
const UNMEASURED_DIAG: Record<string, true> = { deaf: true, no_rf: true, no_peer: true };

/** Whether loss, SNR and rate describe real decoded traffic. With nothing
 *  decoded they are not measured and render as a dash, never 0.0% loss. */
export function wfbMeasured(w: { packets_received?: number | null; link_diag?: string | null } | null | undefined): boolean {
  if (!w) return false;
  if (w.link_diag && UNMEASURED_DIAG[w.link_diag]) return false;
  return typeof w.packets_received === "number" && w.packets_received > 0;
}
