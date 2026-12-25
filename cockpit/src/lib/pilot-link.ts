// The operator link to the drone's pilot: `WS /api/v1/pilot/stream` (ticket
// scope `pilot.control`). One socket per cockpit, held by the shell on a node
// that flies, whichever screen is up. It carries:
//   - stick `input` frames (50 Hz while a controller or the on-screen sticks
//     stream), `release` when they stop, and `session.take` to move the single
//     stick session to this surface;
//   - pilot `action`s (pause, take_control, launch, profile:…), each answered
//     by an `action_result` matched on its id;
//   - a 1 Hz `hb` while no input streams, which is the surface heartbeat the
//     pilot's link-loss failsafe watches;
//   - `bye` when the cockpit leaves on purpose (the link closes or the page
//     goes away).
// Every frame carries this page's instance id (`sid`), kept across redials,
// so the pilot watches each open cockpit's link on its own.
// The server pushes the `pilot` state at 10 Hz; it lands in the nav-stream
// store through the same parser the nav stream uses, so every reader sees one
// pilot state whichever socket delivered it.

import { create } from "zustand";

import { parseNavFrame } from "@/lib/nav-stream";
import { ReconnectBackoff } from "@/lib/reconnect-backoff";
import { coalescingSender } from "@ados/web-shared/pilot-coalesce.ts";
import { WS_TICKET_PROTOCOL } from "@ados/web-shared/ws-ticket.ts";
import { mintWsTicket } from "@ados/web-shared/ws-ticket-mint.ts";
import { useNavStreamStore } from "@/stores/nav-stream-store";

export const PILOT_STREAM_SCOPE = "pilot.control";
export const PILOT_STREAM_PATH = "/api/v1/pilot/stream";
/** Heartbeat interval while no input streams. */
export const PILOT_HB_MS = 1000;
/** An action with no result after this long reports a timeout. */
export const ACTION_TIMEOUT_MS = 3000;
/** The server keeps alive every second; silent this long, or still opening
 *  after it, means redial. */
const PILOT_SILENT_MS = 5000;

/** One frame to the pilot, before the page's instance id is added. */
interface OutboundFrame {
  op: string;
  [field: string]: unknown;
}

/** `[roll, pitch, throttle, yaw]`, each in [-1, 1], deadzone applied. */
export type PilotAxes = readonly [number, number, number, number];

export type PilotSource = "cockpit" | "kiosk";

export interface ActionResult {
  ok: boolean;
  err?: string;
}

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

function newSessionId(): number {
  const word = new Uint32Array(1);
  crypto.getRandomValues(word);
  // Never 0: the pilot reads 0 as "no session".
  return word[0] === 0 ? 1 : word[0];
}

/** This surface's stick session id (a u32), fixed for the page's lifetime. */
export const PILOT_SESSION: number = typeof crypto !== "undefined" ? newSessionId() : 1;

function newInstanceId(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** This page's surface instance id (32 hex), fixed for the page's lifetime. */
export const PILOT_SID: string = typeof crypto !== "undefined" ? newInstanceId() : "0".repeat(32);

let socket: WebSocket | null = null;
/** The open socket's sender: on a slow link only the newest stick waits. */
let sendFrame: ((frame: OutboundFrame) => boolean) | null = null;
let src: PilotSource = "cockpit";
let seq = 0;
let actionSeq = 0;
const pendingActions = new Map<string, { resolve: (r: ActionResult) => void; timer: ReturnType<typeof setTimeout> }>();

function send(frame: OutboundFrame): boolean {
  return sendFrame?.({ ...frame, sid: PILOT_SID }) ?? false;
}

/** Stream one stick sample. Returns false when the link is not open. */
export function sendPilotInput(axes: PilotAxes, buttons: number): boolean {
  const ok = send({
    op: "input",
    src,
    session: PILOT_SESSION,
    seq: ++seq,
    t_ms: Date.now(),
    axes: [axes[0], axes[1], axes[2], axes[3]],
    buttons,
  });
  if (ok && !usePilotLinkStore.getState().streaming) usePilotLinkStore.getState().setStreaming(true);
  return ok;
}

/** Stop streaming: the pilot brakes to a hold. */
export function releasePilotInput(): void {
  if (usePilotLinkStore.getState().streaming) usePilotLinkStore.getState().setStreaming(false);
  send({ op: "release", src, session: PILOT_SESSION });
}

/** Move the single stick session to this surface. */
export function takePilotSession(): boolean {
  return send({ op: "session.take", src, session: PILOT_SESSION });
}

/** Send a pilot action and resolve with its result (or a timeout / no-link
 *  failure; never rejects). */
export function sendPilotAction(name: string, args?: Record<string, unknown>): Promise<ActionResult> {
  const id = `${PILOT_SESSION}-${++actionSeq}`;
  const frame: OutboundFrame = { op: "action", name, src, id };
  if (args) frame.args = args;
  if (!send(frame)) return Promise.resolve({ ok: false, err: "no pilot link" });
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      pendingActions.delete(id);
      resolve({ ok: false, err: "no response" });
    }, ACTION_TIMEOUT_MS);
    pendingActions.set(id, { resolve, timer });
  });
}

/** Answer every waiting action: the link closed, so no result can come. */
function failPendingActions(): void {
  for (const w of pendingActions.values()) {
    clearTimeout(w.timer);
    w.resolve({ ok: false, err: "closed" });
  }
  pendingActions.clear();
}

/** Handle one server frame: pilot state into the nav-stream store, action
 *  results to their waiting caller. Exported for tests. */
export function handlePilotFrame(raw: unknown): void {
  if (typeof raw !== "object" || raw === null) return;
  const f = raw as { kind?: unknown; id?: unknown; ok?: unknown; err?: unknown };
  if (f.kind === "action_result") {
    if (typeof f.id !== "string") return;
    const waiter = pendingActions.get(f.id);
    if (!waiter) return;
    pendingActions.delete(f.id);
    clearTimeout(waiter.timer);
    waiter.resolve({ ok: f.ok === true, err: typeof f.err === "string" ? f.err : undefined });
    return;
  }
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

/** Open the pilot link. Returns a cleanup that releases input and closes. */
export function connectPilotLink(source: PilotSource): () => void {
  if (typeof window === "undefined") return () => {};
  src = source;
  const store = usePilotLinkStore.getState();
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const url = `${proto}//${location.host}${PILOT_STREAM_PATH}`;
  const backoff = new ReconnectBackoff(1000, 10_000);
  const controller = new AbortController();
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
    sendFrame = coalescingSender(socket);
    armSilence();
    socket.onopen = () => {
      backoff.opened();
      armSilence();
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
      sendFrame = null;
      clearTimeout(silentTimer ?? undefined);
      usePilotLinkStore.getState().setStreaming(false);
      failPendingActions();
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
    if (!usePilotLinkStore.getState().streaming) send({ op: "hb", src });
  }, PILOT_HB_MS);

  void connect();

  const bye = () => send({ op: "bye", src });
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
    failPendingActions();
    if (socket) {
      socket.onclose = null;
      try {
        socket.close();
      } catch {
        // ignore
      }
      socket = null;
      sendFrame = null;
    }
    usePilotLinkStore.getState().setLink("closed");
  };
}
