// One-shot WebSocket ticket, shared by every authenticated WS dial on every
// surface (byte copy in Mission Control, gated by the master
// scripts/check-cockpit-spec.sh).
//
// A browser cannot set an `X-ADOS-Key` header on a WebSocket handshake, so the
// credential is exchanged for a one-shot ticket at `POST /api/_ws/ticket` and
// carried as a subprotocol value on the dial: `[WS_TICKET_PROTOCOL, ticket]`.
// The ticket rides the subprotocol header rather than the URL: URLs end up in
// DevTools, HAR exports and reverse-proxy access logs. Which credential a
// surface presents (the page's own session or key, or a paired node's key) is
// the surface's choice: each wraps `requestWsTicket` in its own mint.

/** Subprotocol marker the agent expects as the first entry when a browser
 *  presents a one-shot ticket. The agent echoes this exact value back on
 *  accept (RFC 6455). */
export const WS_TICKET_PROTOCOL = "ados-ws-ticket";

/** The mint route on the agent's front. */
export const WS_TICKET_PATH = "/api/_ws/ticket";

/** Scope strings the agent accepts at the mint route (`TICKET_SCOPES` in
 *  `ados-control/src/routes/ws_ticket.rs`, plus its two bound prefixes). */
export type WsAuthScope =
  | "setup.cloudflare_logs"
  | "gs.pic_events"
  | "gs.mavlink_ws"
  | "gs.uplink_events"
  | "gs.mesh_events"
  | "gs.button_events"
  | "vision.detections"
  | "nav.stream"
  | "pilot.control"
  | "fc.setup"
  | `plugins.install_job:${string}`
  | `plugins.http:${string}`;

/** The ticket scope for one plugin install job's progress stream. The agent
 *  binds the ticket to the job, so it opens that job's stream and no other. */
export function installJobTicketScope(jobId: string): WsAuthScope {
  return `plugins.install_job:${jobId}`;
}

/** The ticket scope for a WebSocket to one plugin's own HTTP server through
 *  the agent passthrough (`/api/plugins/{id}/x/*`). Bound to the plugin id,
 *  so a ticket opens that plugin's sockets and no other's. */
export function pluginHttpTicketScope(pluginId: string): WsAuthScope {
  return `plugins.http:${pluginId}`;
}

/** The subprotocol list for a dial carrying `ticket` (empty when none). */
export function ticketProtocols(ticket: string | null): string[] {
  return ticket ? [WS_TICKET_PROTOCOL, ticket] : [];
}

export interface TicketRequestOptions {
  signal?: AbortSignal;
  /** The fetch to mint with (a surface's deadline-bounded fetch); the global
   *  `fetch` when omitted. */
  fetch?: (url: string, init: RequestInit) => Promise<Response>;
}

/**
 * Exchange `credential` (request headers: a pairing key or a dashboard
 * session; empty on-box, where the mint needs none) for a one-shot ticket
 * scoped to `scope`, at the agent whose origin is `baseUrl` (empty for the
 * page's own origin). Throws on a non-OK response or a body with no ticket.
 */
export async function requestWsTicket(
  baseUrl: string,
  credential: Record<string, string>,
  scope: WsAuthScope,
  opts: TicketRequestOptions = {},
): Promise<string> {
  const doFetch = opts.fetch ?? ((url: string, init: RequestInit) => fetch(url, init));
  const res = await doFetch(`${baseUrl.replace(/\/$/, "")}${WS_TICKET_PATH}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...credential },
    body: JSON.stringify({ scope }),
    signal: opts.signal,
  });
  if (!res.ok) throw new Error(`ticket mint failed: HTTP ${res.status}`);
  const body = (await res.json()) as { ticket?: unknown } | null;
  if (typeof body?.ticket !== "string" || !body.ticket) throw new Error("ticket mint response missing ticket");
  return body.ticket;
}
