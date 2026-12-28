// The operator link to the drone's pilot, in the shared client's frames
// (`web-shared/src/pilot-wire.ts`). One socket per cockpit, held by the shell
// on a node that flies, whichever screen is up. It streams sticks at 50 Hz
// while a controller or the on-screen sticks fly, a 1 Hz heartbeat otherwise,
// and says `bye` when the cockpit leaves on purpose (the link closes or the
// page goes away).
// The server pushes the `pilot` state at 10 Hz; it lands in the nav-stream
// store through the same parser the nav stream uses, so every reader sees one
// pilot state whichever socket delivered it.
//
// On a ground station the link is to one drone of its fleet, named on every
// frame; while it is not known for certain which, nothing is sent and an action
// answers with the reason.

import { create } from "zustand";

import { parseNavFrame } from "@/lib/nav-stream";
import { ReconnectBackoff } from "@/lib/reconnect-backoff";
import {
  PILOT_CLOSED,
  PILOT_HB_MS,
  PILOT_STREAM_PATH,
  PILOT_STREAM_SCOPE,
  PilotClient,
  coalescingSender,
  type PilotActionOutcome,
  type PilotAxes,
} from "@ados/web-shared/pilot-wire.ts";
import { WS_TICKET_PROTOCOL } from "@ados/web-shared/ws-ticket.ts";
import { mintWsTicket } from "@ados/web-shared/ws-ticket-mint.ts";
import { useNavStreamStore } from "@/stores/nav-stream-store";

/** The server keeps alive every second; silent this long, or still opening
 *  after it, means redial. */
const PILOT_SILENT_MS = 5000;

export type PilotSource = "cockpit" | "kiosk";

export type PilotLinkState = "closed" | "connecting" | "connected";

interface PilotLinkStore {
  link: PilotLinkState;
  /** True while this surface streams stick input. */
  streaming: boolean;
  setLink: (link: PilotLinkState) => void;
  setStreaming: (streaming: boolean) => void;
}

export const usePilotLinkStore = create<PilotLinkStore>((set) => ({
  link: "closed",
  streaming: false,
  setLink: (link) => set({ link }),
  setStreaming: (streaming) => set({ streaming }),
}));

const pilot = new PilotClient("cockpit");
/** This page's stick session id, fixed for its lifetime. */
export const PILOT_SESSION = pilot.session;
/** This page's surface instance id, fixed for its lifetime. */
export const PILOT_SID = pilot.sid;

/** Stream one stick sample. Returns false when the link is not open. */
export function sendPilotInput(axes: PilotAxes, buttons: number): boolean {
  const ok = pilot.input(axes, buttons);
  if (ok && !usePilotLinkStore.getState().streaming) usePilotLinkStore.getState().setStreaming(true);
  return ok;
}

/** Stop streaming: the pilot brakes to a hold. */
export function releasePilotInput(): void {
  if (usePilotLinkStore.getState().streaming) usePilotLinkStore.getState().setStreaming(false);
  pilot.release();
}

/** Move the single stick session to this surface. */
export function takePilotSession(): boolean {
  return pilot.take();
}

/** Send a pilot action and resolve with its result (or a timeout / no-link
 *  failure; never rejects). */
export function sendPilotAction(name: string, args?: Record<string, unknown>): Promise<PilotActionOutcome> {
  return pilot.action(name, args);
}

/** Handle one server frame: action results to their waiting caller, pilot
 *  state into the nav-stream store. */
function handlePilotFrame(raw: unknown): void {
  if (pilot.answer(raw)) return;
  const frame = parseNavFrame(raw);
  if (frame) useNavStreamStore.getState().ingest(frame);
}

/** Which surface the cockpit opens the pilot link as, or null for none: only a
 *  node that flies opens it, a kiosk ground station as the kiosk, and never
 *  in demo mode, whose pilot frames are local and would alternate with live
 *  ones in the same store slot. */
export function pilotLinkSource(i: { flies: boolean; groundStation: boolean; kiosk: boolean; demo: boolean }): PilotSource | null {
  if (!i.flies || i.demo) return null;
  return i.kiosk && i.groundStation ? "kiosk" : "cockpit";
}

/** The drone a link is to: a ground station's selection, or nobody named on a
 *  drone's own cockpit. */
export interface PilotLinkTarget {
  deviceId: string | null;
  /** Why nothing may be sent (a refusal code), or null. */
  block: string | null;
}

const OWN_DRONE: PilotLinkTarget = { deviceId: null, block: null };

/** Open the pilot link. Returns a cleanup that releases input and closes: the
 *  drone it was to is told, and its state goes with it. */
export function connectPilotLink(source: PilotSource, target: PilotLinkTarget = OWN_DRONE): () => void {
  if (typeof window === "undefined") return () => {};
  pilot.src = source;
  pilot.target = target.deviceId;
  pilot.blocked = target.block;
  const store = usePilotLinkStore.getState();
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const url = `${proto}//${location.host}${PILOT_STREAM_PATH}`;
  const backoff = new ReconnectBackoff(1000, 10_000);
  const controller = new AbortController();
  let socket: WebSocket | null = null;
  let closed = false;
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let silentTimer: ReturnType<typeof setTimeout> | null = null;

  const scheduleReconnect = () => {
    if (closed || reconnectTimer) return;
    store.setLink("connecting");
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      void connect();
    }, backoff.next());
  };
  const armSilence = () => {
    clearTimeout(silentTimer ?? undefined);
    silentTimer = setTimeout(() => socket?.close(), PILOT_SILENT_MS);
  };

  const connect = async () => {
    if (closed) return;
    store.setLink("connecting");
    const ticket = await mintWsTicket(PILOT_STREAM_SCOPE, controller.signal);
    if (closed) return;
    try {
      socket = ticket ? new WebSocket(url, [WS_TICKET_PROTOCOL, ticket]) : new WebSocket(url);
    } catch {
      socket = null;
      scheduleReconnect();
      return;
    }
    pilot.attach(coalescingSender(socket));
    armSilence();
    socket.onopen = () => {
      backoff.opened();
      armSilence();
      pilot.subscribe();
      store.setLink("connected");
    };
    socket.onmessage = (msg) => {
      armSilence();
      let frame: unknown;
      try {
        frame = JSON.parse(typeof msg.data === "string" ? msg.data : "");
      } catch {
        return; // malformed frame: ignored
      }
      // A node with no pilot answers one error frame and closes; that is not
      // a working session, so it must not reset the backoff to 1 s.
      if ((frame as { kind?: unknown } | null)?.kind !== "error") backoff.message();
      handlePilotFrame(frame);
    };
    socket.onclose = () => {
      socket = null;
      pilot.attach(null);
      clearTimeout(silentTimer ?? undefined);
      usePilotLinkStore.getState().setStreaming(false);
      pilot.failPending(PILOT_CLOSED);
      scheduleReconnect();
    };
    socket.onerror = () => {
      try {
        socket?.close();
      } catch {
        // already closing
      }
    };
  };

  const hb = setInterval(() => {
    if (!usePilotLinkStore.getState().streaming) pilot.heartbeat();
  }, PILOT_HB_MS);

  void connect();

  const bye = () => void pilot.bye();
  window.addEventListener("pagehide", bye);

  return () => {
    closed = true;
    window.removeEventListener("pagehide", bye);
    controller.abort();
    clearInterval(hb);
    clearTimeout(reconnectTimer ?? undefined);
    clearTimeout(silentTimer ?? undefined);
    releasePilotInput();
    bye();
    pilot.failPending(PILOT_CLOSED);
    if (socket) {
      socket.onclose = null;
      try {
        socket.close();
      } catch {
        // ignore
      }
      socket = null;
      pilot.attach(null);
    }
    if (target.deviceId !== null) useNavStreamStore.setState({ pilot: null, pilotRaw: null });
    usePilotLinkStore.getState().setLink("closed");
  };
}
