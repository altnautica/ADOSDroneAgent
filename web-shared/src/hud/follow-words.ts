/**
 * @module hud/follow-words
 * @description The follow's hold and stop reasons in the spec's words. A
 * refused lease or goal reads as the pilot's own reason (`refusal.*`) rather
 * than the bare fact that it was refused; a `follow.stopped` reason is the
 * pilot's revoke reason, a refusal code, or the follow's own.
 *
 * @license GPL-3.0-only
 */

import type { FollowState } from "./nav-types";
import { refusalText } from "./refusal";
import { hasSpecText, specText } from "./spec-text";

/** How long a surface shows that the follow ended on its own. */
export const FOLLOW_STOPPED_SHOW_MS = 10_000;

/** Hold reasons that only say a refusal happened. */
const REFUSED: readonly string[] = ["lease-refused", "goal-refused"];

/** Why the follow holds, or null while it does not or names nothing known. */
export function followHoldText(f: FollowState | null): string | null {
  if (!f || (f.phase !== "holding" && f.phase !== "holding-await-operator") || !f.holdReason) return null;
  if (REFUSED.includes(f.holdReason) && f.refusal) return refusalText(f.refusal);
  const key = `follow.hold_reason.${f.holdReason}`;
  return hasSpecText(key) ? specText(key) : null;
}

/** `Follow stopped: Paused by the operator` for a `follow.stopped` reason. */
export function followStoppedText(reason: string): string {
  const key = `follow.stop_reason.${reason.replace(/_/g, "-")}`;
  return specText("follow.stopped", { reason: hasSpecText(key) ? specText(key) : refusalText(reason) });
}
