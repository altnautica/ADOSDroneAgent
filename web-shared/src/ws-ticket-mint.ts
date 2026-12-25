// The ticket mint for a page the agent serves itself: on-box the mint needs no
// credential; off-box the stored session or key rides along. A failed mint
// returns null so the caller dials bare.

import { credentialHeaders } from "./api-fetch";
import { withDeadline } from "./deadline";
import { requestWsTicket, type WsAuthScope } from "./ws-ticket";

/** A mint with no answer after this long counts as failed. */
export const TICKET_TIMEOUT_MS = 3000;

export async function mintWsTicket(scope: WsAuthScope, signal?: AbortSignal): Promise<string | null> {
  try {
    return await withDeadline(TICKET_TIMEOUT_MS, signal, (s) => requestWsTicket("", credentialHeaders(), scope, { signal: s }));
  } catch {
    return null;
  }
}
