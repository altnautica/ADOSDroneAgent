// The ticket mint for a page the agent serves itself: on-box the mint needs no
// credential; off-box the stored session or key rides along. A failed mint
// returns null so the caller dials bare.

import { credentialHeaders } from "./api-fetch";
import { requestWsTicket, type WsAuthScope } from "./ws-ticket";

export async function mintWsTicket(scope: WsAuthScope, signal?: AbortSignal): Promise<string | null> {
  try {
    return await requestWsTicket("", credentialHeaders(), scope, { signal });
  } catch {
    return null;
  }
}
