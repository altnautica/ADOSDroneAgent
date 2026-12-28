// The fleet router form: what a draft changes and what still keeps it from
// being saved. The draft holds only what the operator touched, so a poll moves
// every other field and never the draft.

import type { FleetRouterUpdate, FleetRouterView } from "../agent-api.generated";

export interface RouterDraft {
  enabled?: boolean;
  ssid?: string;
  passphrase?: string;
  /** The MAC address of the wired port, empty for automatic. */
  interface?: string;
}

/** What saving `draft` sends, null when it changes nothing. */
export function routerUpdate(view: FleetRouterView, draft: RouterDraft): FleetRouterUpdate | null {
  const update: FleetRouterUpdate = {};
  if (draft.enabled !== undefined && draft.enabled !== view.enabled) update.enabled = draft.enabled;
  if (draft.ssid !== undefined && draft.ssid !== view.ssid) update.ssid = draft.ssid;
  if (draft.passphrase) update.passphrase = draft.passphrase;
  if (draft.interface !== undefined && draft.interface !== view.interface) update.interface = draft.interface;
  return Object.keys(update).length > 0 ? update : null;
}

export type FieldFault = "missing" | "invalid" | null;

/** What is wrong with the name and the passphrase as the draft leaves them, by
 *  the rules the node checks them with. */
export function routerFaults(view: FleetRouterView, draft: RouterDraft): { ssid: FieldFault; passphrase: FieldFault } {
  const enabled = draft.enabled ?? view.enabled;
  const ssid = draft.ssid ?? view.ssid;
  const passphrase = draft.passphrase ?? "";

  let ssidFault: FieldFault = null;
  if (ssid === "") {
    // The node keeps a saved name when an empty one is sent.
    if (enabled || view.ssid !== "") ssidFault = "missing";
  } else if (new TextEncoder().encode(ssid).length > 32 || /\p{Cc}/u.test(ssid) || ssid.trim() !== ssid) {
    ssidFault = "invalid";
  }

  let passphraseFault: FieldFault = null;
  if (passphrase === "") {
    if (enabled && !view.passphrase_set) passphraseFault = "missing";
  } else if (!/^[\x20-\x7e]{8,63}$/.test(passphrase) || passphrase.trim() !== passphrase) {
    passphraseFault = "invalid";
  }
  return { ssid: ssidFault, passphrase: passphraseFault };
}

/** Whether the operator has a port to choose: several are there, or the saved
 *  one is gone. */
export function choosesPort(view: FleetRouterView): boolean {
  return view.ports.length > 1 || (view.interface !== "" && !view.ports.some((p) => p.mac === view.interface));
}
