// The setup transport for a page the agent serves itself (dashboard,
// cockpit): requests on the page's own origin through `apiFetch`, and the
// setup stream held open with a fresh `fc.setup` ticket per dial.

import { ApiError, apiFetch } from "../api-fetch";
import { ticketProtocols } from "../ws-ticket";
import { mintWsTicket } from "../ws-ticket-mint";
import { FC_SETUP_SCOPE, SetupRequestError, fcSetupUrls, type SetupTransport } from "./client";
import { parseFrame } from "./parse";
import type { SetupFrame } from "./types";

/** An `ApiError` as the setup client's error, carrying the engine's key. */
function toSetupError(err: unknown): unknown {
  if (!(err instanceof ApiError)) return err;
  const body = err.body;
  const key = body && typeof body === "object" && "err" in body && typeof body.err === "string" ? body.err : null;
  return new SetupRequestError(err.status, key, err.message);
}

async function call(path: string, init: { method: "GET" | "POST"; body?: unknown; signal?: AbortSignal }): Promise<unknown> {
  try {
    return await apiFetch<unknown>(path, init);
  } catch (err) {
    throw toSetupError(err);
  }
}

const STREAM_RETRY_MIN_MS = 1000;
const STREAM_RETRY_MAX_MS = 15_000;
/** The server keeps alive at 1 Hz; silent this long means redial. */
const STREAM_SILENT_MS = 5000;

/**
 * Hold the setup stream open: dial with a fresh `fc.setup` ticket, hand every
 * parsed frame to `onFrame`, and redial with backoff after a close or a silent
 * socket. `onOpen` fires on each (re)connect. `onUp` reports the stream up on
 * each open and down on each close, or when no socket opened within the
 * silence window (the watchdog drops a socket silent that long, reports down
 * and redials at once, without waiting for its close event). Returns the stop
 * function.
 */
export function openSetupStream(
  onFrame: (frame: SetupFrame) => void,
  onOpen?: () => void,
  onUp?: (up: boolean) => void,
): () => void {
  let stopped = false;
  let socket: WebSocket | null = null;
  let retry: number | undefined;
  let watchdog: number | undefined;
  let delay = STREAM_RETRY_MIN_MS;
  const abort = new AbortController();

  const scheduleRedial = () => {
    if (stopped || retry !== undefined) return;
    retry = window.setTimeout(() => {
      retry = undefined;
      void dial();
    }, delay);
    delay = Math.min(STREAM_RETRY_MAX_MS, delay * 2);
  };

  // A silent socket is dead now: on a dead link the browser fires `close`
  // only after its closing handshake times out, so report down and redial
  // here rather than from that late event.
  const dropSilent = () => {
    const ws = socket;
    if (!ws) return;
    ws.onopen = null;
    ws.onmessage = null;
    ws.onclose = null;
    socket = null;
    onUp?.(false);
    ws.close();
    scheduleRedial();
  };

  const armWatchdog = () => {
    window.clearTimeout(watchdog);
    watchdog = window.setTimeout(dropSilent, STREAM_SILENT_MS);
  };

  async function dial(): Promise<void> {
    const ticket = await mintWsTicket(FC_SETUP_SCOPE, abort.signal);
    if (stopped) return;
    const ws = new WebSocket(fcSetupUrls.stream(window.location), ticketProtocols(ticket));
    socket = ws;
    ws.onopen = () => {
      armWatchdog();
      window.clearTimeout(upTimer);
      onUp?.(true);
      onOpen?.();
    };
    ws.onmessage = (ev) => {
      delay = STREAM_RETRY_MIN_MS;
      armWatchdog();
      const frame = typeof ev.data === "string" ? parseFrame(ev.data) : null;
      if (frame) onFrame(frame);
    };
    ws.onclose = () => {
      window.clearTimeout(watchdog);
      if (socket === ws) socket = null;
      if (!stopped) onUp?.(false);
      scheduleRedial();
    };
  }

  const upTimer = window.setTimeout(() => onUp?.(false), STREAM_SILENT_MS);
  void dial();
  return () => {
    stopped = true;
    window.clearTimeout(upTimer);
    abort.abort();
    window.clearTimeout(retry);
    window.clearTimeout(watchdog);
    socket?.close();
    socket = null;
  };
}

/** The agent this page is served from. */
export const pageSetupTransport: SetupTransport = {
  get: (path, signal) => call(path, { method: "GET", signal }),
  post: (path, body) => call(path, { method: "POST", body: body ?? {} }),
  openStream: openSetupStream,
};
