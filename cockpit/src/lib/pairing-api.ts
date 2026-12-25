// Pairing writes for the Pair screen, plus the guard each Pair action
// carries.

import type { BindSession } from "@/lib/bind-phase";
import { isArmedRefusal, radioWriteBlock, type ArmedReading } from "@ados/web-shared/api/radio-gate.ts";
import { apiFetch, SLOW_TIMEOUT_MS } from "@ados/web-shared/api-fetch.ts";
import { withArmedRetry } from "@ados/web-shared/api/armed-retry.ts";

const UNPAIR_PATHS = { owner: "/api/pairing/unpair", rf: "/api/wfb/pair/unpair" } as const;

/** Release this node from its Mission Control owner (`owner`) or its radio
 *  peer (`rf`). The agent refuses either while the vehicle may be armed; that
 *  refusal asks `confirm`, and a yes repeats it with `?force=1`. Resolves
 *  `done`, or, when the operator declines, why it was held back: the arm state
 *  `readArmed` reports, read as unknown when the snapshot says disarmed (the
 *  agent's refusal is newer). Any other failure throws. */
export async function unpair(
  target: keyof typeof UNPAIR_PATHS,
  confirm: () => Promise<boolean>,
  readArmed: () => Promise<ArmedReading | null>,
): Promise<"done" | "armed" | "armedUnknown"> {
  const path = UNPAIR_PATHS[target];
  try {
    await withArmedRetry((force) => apiFetch(force ? `${path}?force=1` : path, { method: "POST", timeoutMs: SLOW_TIMEOUT_MS, body: {} }), confirm);
    return "done";
  } catch (err) {
    if (!isArmedRefusal(err)) throw err;
    return radioWriteBlock(await readArmed().catch(() => null)) ?? "armedUnknown";
  }
}

/** The bind steps that still wait on the peer, which Cancel can stop. */
const CANCELLABLE_BIND = new Set(["opening_tunnel", "waiting_peer"]);

/** Whether the agent's bind session (`GET /api/wfb/pair/local-bind`) is
 *  waiting, so Cancel shows whichever tab started it. */
export function bindCancellable(b: BindSession | null | undefined): boolean {
  const state = b?.state ?? b?.phase;
  return typeof state === "string" && CANCELLABLE_BIND.has(state);
}

/** The confirm gate on each Pair action (ledger P3). Unpairing cuts the
 *  owner's access or the radio key, so both are guarded; the rest are not
 *  destructive. */
export const PAIR_ACTION_GUARD = {
  ownerUnpair: "guarded",
  rfBind: "none",
  rfUnpair: "guarded",
  phoneApprove: "none",
  phoneReject: "none",
} as const satisfies Record<string, "none" | "guarded" | "slide">;
