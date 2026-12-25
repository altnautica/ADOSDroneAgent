// Pilot actions from the dashboard: the Home countdown card's buttons (Cancel
// on a low-battery return; Skip waypoint, Return and Land here on a mission
// stall) and the place choice, over the pilot stream the cockpit flies on, in
// the shared client's frames (`web-shared/src/pilot-wire.ts`).
//
// The link opens on the first action and then stays, with a 1 Hz `hb`, while
// the page lives (redialled if it drops). The pilot counts an action as an
// operator surface speaking and from then on watches that surface for link
// loss, so a surface that acted must keep answering rather than fall silent
// after one frame. State frames the server pushes are ignored: the dashboard
// reads the pilot from the nav-status poll.

import {
  PILOT_ACTION_TIMEOUT_MS,
  PILOT_HB_MS,
  PILOT_NO_LINK,
  PILOT_STREAM_PATH,
  PILOT_STREAM_SCOPE,
  PilotClient,
  coalescingSender,
  type PilotActionOutcome,
  type PilotSocket,
} from "@ados/web-shared/pilot-wire.ts";
import { ticketProtocols } from "@ados/web-shared/ws-ticket.ts";
import { mintWsTicket } from "@ados/web-shared/ws-ticket-mint.ts";

/** Wait before redialling a dropped link. */
export const REDIAL_MS = 2000;

/** The part of a browser WebSocket the link uses. */
export interface SocketLike extends PilotSocket {
  close(): void;
  onopen: (() => void) | null;
  onmessage: ((e: { data: unknown }) => void) | null;
  onclose: (() => void) | null;
  onerror: (() => void) | null;
}

export interface PilotLinkDeps {
  dial: (url: string, protocols: string[]) => SocketLike;
  ticket: () => Promise<string | null>;
  url: () => string;
}

const OPEN = 1;

/** One pilot link for the page. */
export class PilotActionLink {
  private readonly pilot = new PilotClient("dashboard");
  private socket: SocketLike | null = null;
  private opening: Promise<void> | null = null;
  private hb: ReturnType<typeof setInterval> | null = null;
  private redial: ReturnType<typeof setTimeout> | null = null;
  private closed = false;
  /** This link's surface instance id. */
  readonly sid = this.pilot.sid;

  constructor(private readonly deps: PilotLinkDeps) {}

  /** Send a pilot action and resolve with its result, a timeout or a
   *  no-link failure; never rejects. */
  async send(name: string): Promise<PilotActionOutcome> {
    await this.open();
    return this.pilot.action(name);
  }

  /** Close the link for good, saying `bye`: pending actions answer "no
   *  pilot link". */
  close(): void {
    this.closed = true;
    this.pilot.bye();
    this.pilot.attach(null);
    clearInterval(this.hb ?? undefined);
    clearTimeout(this.redial ?? undefined);
    this.socket?.close();
    this.socket = null;
    this.pilot.failPending(PILOT_NO_LINK);
  }

  /** Wait for an open socket, dialling it when there is none. */
  private open(): Promise<void> {
    if (this.closed || this.socket?.readyState === OPEN) return Promise.resolve();
    this.opening ??= this.dial().finally(() => {
      this.opening = null;
    });
    return this.opening;
  }

  private async dial(): Promise<void> {
    const ticket = await this.deps.ticket();
    if (this.closed) return;
    let socket: SocketLike;
    try {
      socket = this.deps.dial(this.deps.url(), ticketProtocols(ticket));
    } catch {
      return;
    }
    this.socket = socket;
    this.pilot.attach(coalescingSender(socket));
    socket.onmessage = (e) => this.onMessage(e.data);
    socket.onerror = () => socket.close();
    socket.onclose = () => {
      if (this.socket !== socket) return;
      this.socket = null;
      this.pilot.attach(null);
      clearInterval(this.hb ?? undefined);
      this.hb = null;
      this.pilot.failPending(PILOT_NO_LINK);
      // Once this surface has acted it keeps its link.
      if (!this.closed) this.redial = setTimeout(() => void this.open(), REDIAL_MS);
    };
    return new Promise((resolve) => {
      const timer = setTimeout(resolve, PILOT_ACTION_TIMEOUT_MS);
      socket.onopen = () => {
        clearTimeout(timer);
        clearInterval(this.hb ?? undefined);
        this.hb = setInterval(() => this.pilot.heartbeat(), PILOT_HB_MS);
        resolve();
      };
    });
  }

  private onMessage(data: unknown): void {
    try {
      this.pilot.answer(JSON.parse(typeof data === "string" ? data : ""));
    } catch {
      // A malformed frame answers nothing.
    }
  }
}

let link: PilotActionLink | null = null;

/** Send a pilot action over the page's pilot link (opened on first use). */
export function sendPilotAction(name: string): Promise<PilotActionOutcome> {
  if (!link) {
    link = new PilotActionLink({
      dial: (url, protocols) => new WebSocket(url, protocols) as unknown as SocketLike,
      ticket: () => mintWsTicket(PILOT_STREAM_SCOPE),
      url: () => `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}${PILOT_STREAM_PATH}`,
    });
    const page = link;
    // Closed for good; a page restored from the back-forward cache dials anew.
    window.addEventListener(
      "pagehide",
      () => {
        page.close();
        if (link === page) link = null;
      },
      { once: true },
    );
  }
  return link.send(name);
}
