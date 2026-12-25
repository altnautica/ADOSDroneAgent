// Pure tone mapping for the Radio link screen, kept out of the component so it
// is unit-testable. The state's words are `wfbStateLabel`.

import type { RadioLinkState } from "@ados/web-shared/agent-api.generated.ts";
import type { Tone } from "@ados/web-shared/tone.ts";

const LINK_TONES: Record<RadioLinkState, Tone> = {
  connected: "ok",
  degraded: "warn",
  rf_unverified: "warn",
  stale: "warn",
  connecting: "muted",
  searching: "muted",
  binding: "muted",
  auto_pairing: "muted",
  unpaired: "muted",
  absent: "muted",
  disconnected: "err",
  blocked_unpaired: "err",
  no_injection: "err",
  reg_blocked: "err",
  no_adapter: "err",
};

/** The tone of a link state; no state, or one this build does not know, is
 *  never healthy. */
export function linkTone(state: string | undefined): Tone {
  return LINK_TONES[state as RadioLinkState] ?? "err";
}

/** The regulatory domain as one name everywhere: the raw `global` token is the
 *  "Unrestricted" setting in Settings › Region. Null when not reported. */
export function regionLabelKey(domain: string | null | undefined): "cockpit.link.regionUnrestricted" | null {
  return domain != null && domain.toLowerCase() === "global" ? "cockpit.link.regionUnrestricted" : null;
}
