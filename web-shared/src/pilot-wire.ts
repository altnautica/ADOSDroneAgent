// The pilot stream's client side, shared by every web surface that talks to the
// drone's pilot (byte copy in Mission Control, gated by the master
// scripts/check-cockpit-spec.sh, so this module has no imports).
//
// `WS /api/v1/pilot/stream` (ticket scope `pilot.control`) carries `pilot.v1`
// request objects as JSON: stick `input` frames, `release` when they stop,
// `session.take` for the single stick session, flight `action`s answered by an
// `action_result` with the same id, a 1 Hz `hb` while no sticks stream, and
// `bye` before a deliberate close. Every frame carries the page's instance id
// (`sid`), kept across redials, so the pilot runs one link-loss timer per open
// page. How a surface dials, authenticates and redials is its own.
//
// A ground station serves the same stream for a whole fleet, so there every
// frame names the drone it is for in `target_device`, by its device id, and
// `subscribe` chooses whose state comes back. A MAVLink system id is no name:
// two drones may use the same one. While a surface has no drone to name it says
// why (`blocked`), and nothing is sent.

/** The WebSocket ticket scope of the pilot stream. */
export const PILOT_STREAM_SCOPE = "pilot.control";
export const PILOT_STREAM_PATH = "/api/v1/pilot/stream";
/** The heartbeat period while no sticks stream. */
export const PILOT_HB_MS = 1000;
/** How long an action waits for the pilot's `action_result`. */
export const PILOT_ACTION_TIMEOUT_MS = 3000;

// The refusal codes this client makes up itself. They read through the spec's
// `refusal.*` text like the pilot's own.
/** The pilot gave no answer in time. */
export const PILOT_NO_ANSWER = "no response";
/** The action was sent with no pilot stream open. */
export const PILOT_NO_LINK = "no pilot link";
/** The stream closed before the answer. */
export const PILOT_CLOSED = "closed";
/** Several drones and none chosen. */
export const TARGET_REQUIRED = "target_required";
/** The ground station does not list the drone. */
export const TARGET_UNKNOWN = "target_unknown";

export type PilotControlMode = "ados" | "fc_manual" | "elrs";

/** Every action name `pilot.v1` accepts. */
export type PilotActionName =
  | "pause"
  | "resume"
  | "take_control"
  | "hand_to_fc"
  | "launch"
  | "takeoff"
  | "land"
  | "rth"
  | "arm"
  | "disarm"
  | "kill"
  | `profile:${"cine" | "normal" | "sport"}`
  | `control_mode:${PilotControlMode}`
  | `avoid:${"brake" | "bypass" | "off"}`
  | "rth_cancel"
  | "mission_skip"
  | "goto"
  | "swarm_resume"
  | "airframe_reset"
  | `vtol:${"fw" | "mc"}`
  | `place_class:${"open" | "confined"}`
  | `rc_receiver:${"absent" | "present"}`;

/** `[roll, pitch, throttle, yaw]`, each in [-1, 1], deadzone applied. */
export type PilotAxes = readonly [number, number, number, number];

/** One client frame: what it asks, and on a ground station for which drone. */
export type PilotOutboundFrame = PilotRequestFrame & {
  /** The drone's device id; absent on a drone's own stream. */
  target_device?: string;
};

type PilotRequestFrame =
  | {
      op: "input";
      src: string;
      sid: string;
      session: number;
      seq: number;
      t_ms: number;
      axes: [number, number, number, number];
      buttons: number;
    }
  | { op: "release"; src: string; sid: string; session: number }
  | { op: "action"; name: string; src: string; sid: string; id: string; args?: Record<string, unknown> }
  | { op: "session.take"; src: string; sid: string; session: number }
  | { op: "hb"; src: string; sid: string }
  | { op: "bye"; src: string; sid: string }
  | { op: "subscribe"; src: string; sid: string };

/** The answer to one action: the pilot's, or this client's own refusal. */
export interface PilotActionOutcome {
  ok: boolean;
  err?: string;
}

/** Puts one frame on the open stream; false when it could not. */
export type PilotSender = (frame: PilotOutboundFrame) => boolean;

function randomFill<T extends Uint8Array | Uint32Array>(words: T): T {
  if (typeof crypto !== "undefined" && "getRandomValues" in crypto) crypto.getRandomValues(words);
  else for (let i = 0; i < words.length; i++) words[i] = Math.floor(Math.random() * 2 ** (8 * words.BYTES_PER_ELEMENT));
  return words;
}

/** A stick session id: a random non-zero u32 (the pilot reads 0 as none). */
export function newSessionId(): number {
  const word = new Uint32Array(1);
  do randomFill(word);
  while (word[0] === 0);
  return word[0];
}

/** A surface instance id: 32 lowercase hex digits from 16 random bytes. */
export function newInstanceId(): string {
  return Array.from(randomFill(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

/** The parts of a WebSocket the pilot sender uses. */
export interface PilotSocket {
  readonly readyState: number;
  readonly bufferedAmount: number;
  send(data: string): void;
}

const SOCKET_OPEN = 1;
/** How often a waiting stick frame checks whether the socket drained. */
const COALESCE_RETRY_MS = 5;

/**
 * The frame sender for one open socket. While the socket still holds unsent
 * bytes, only the newest stick frame waits (an older one is replaced), and
 * it goes out once the buffer drains, so a slow link flies the latest stick
 * rather than a queue of old ones. A release drops the waiting stick frame,
 * so no older stick follows it. Every other frame is sent at once.
 */
export function coalescingSender(socket: PilotSocket): PilotSender {
  let pending: string | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  const flush = () => {
    timer = null;
    if (pending === null) return;
    if (socket.readyState !== SOCKET_OPEN) {
      pending = null;
      return;
    }
    if (socket.bufferedAmount > 0) {
      timer = setTimeout(flush, COALESCE_RETRY_MS);
      return;
    }
    socket.send(pending);
    pending = null;
  };
  return (frame) => {
    if (socket.readyState !== SOCKET_OPEN) return false;
    if (frame.op === "input" && socket.bufferedAmount > 0) {
      pending = JSON.stringify(frame);
      timer ??= setTimeout(flush, COALESCE_RETRY_MS);
      return true;
    }
    if (frame.op === "input" || frame.op === "release") pending = null;
    socket.send(JSON.stringify(frame));
    return true;
  };
}

/** Who holds the pilot's stick session; `session` is null from a pilot that
 *  names no session. */
export interface PilotSessionHolder {
  src: string;
  session: number | null;
}

/** What a deliberate leave of the stream depends on, from one pilot state. */
export interface PilotLeaveState {
  /** Null while the pilot has no FC link: possibly airborne. */
  armed: boolean | null;
  rcAbsent: boolean;
  /** Null while nobody holds the sticks. */
  holder: PilotSessionHolder | null;
  linkLossAction: string | null;
  linkLossS: number | null;
}

export function readPilotLeaveState(data: Record<string, unknown>): PilotLeaveState {
  const num = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : null);
  const session = data.input_session;
  const holder = typeof session === "object" && session !== null ? (session as Record<string, unknown>) : null;
  return {
    armed: typeof data.armed === "boolean" ? data.armed : null,
    rcAbsent: data.rc_receiver === "absent",
    holder: typeof holder?.src === "string" ? { src: holder.src, session: num(holder.session) } : null,
    linkLossAction: typeof data.link_loss_action === "string" ? data.link_loss_action : null,
    linkLossS: num(data.link_loss_s),
  };
}

interface PendingAction {
  resolve: (outcome: PilotActionOutcome) => void;
  timer: ReturnType<typeof setTimeout>;
}

/**
 * One page's side of the pilot stream: its ids, its frames and the actions
 * waiting for an answer. It lives as long as the page; the surface attaches
 * the open socket's sender and takes it away when the socket goes.
 */
export class PilotClient {
  /** This page's stick session. */
  readonly session = newSessionId();
  /** This page's surface instance id. */
  readonly sid = newInstanceId();
  private sender: PilotSender | null = null;
  private seq = 0;
  private actionSeq = 0;
  private readonly pending = new Map<string, PendingAction>();

  /** The device id every frame names, or null on a stream that has only one. To
   *  change it, say `release` and `bye` to the drone flown until now and open a
   *  new stream: states still queued on the old one are that drone's. */
  target: string | null = null;
  /** Why no drone may be sent anything (a refusal code), or null. */
  blocked: string | null = null;

  /** `src` is the surface name the pilot sees on every frame. */
  constructor(public src: string) {}

  /** Route frames to `sender`, or nowhere with null. */
  attach(sender: PilotSender | null): void {
    this.sender = sender;
  }

  get attached(): boolean {
    return this.sender !== null;
  }

  /** Ask for the state of `target`; sent when a stream opens. A stream that
   *  names no drone sends the only one's state unasked. */
  subscribe(): boolean {
    return this.target !== null && this.send({ op: "subscribe", src: this.src, sid: this.sid });
  }

  /** Stream one stick sample. */
  input(axes: PilotAxes, buttons: number): boolean {
    this.seq = (this.seq + 1) >>> 0;
    return this.send({
      op: "input",
      src: this.src,
      sid: this.sid,
      session: this.session,
      seq: this.seq,
      t_ms: Date.now(),
      axes: [axes[0], axes[1], axes[2], axes[3]],
      buttons,
    });
  }

  /** Stop the sticks: the pilot brakes to a hold. */
  release(): boolean {
    return this.send({ op: "release", src: this.src, sid: this.sid, session: this.session });
  }

  /** Take the stick session from another surface. */
  take(): boolean {
    return this.send({ op: "session.take", src: this.src, sid: this.sid, session: this.session });
  }

  /** Keep the pilot's link-loss failsafe counting this page. */
  heartbeat(): boolean {
    return this.send({ op: "hb", src: this.src, sid: this.sid });
  }

  /** This page is leaving the stream on purpose. */
  bye(): boolean {
    return this.send({ op: "bye", src: this.src, sid: this.sid });
  }

  /** Send a flight action and wait for its `action_result`. A refusal, no
   *  certain drone, no link, a closed stream or no answer within `timeoutMs` resolves
   *  `ok: false` with the reason; it never rejects. */
  action(
    name: string,
    args?: Record<string, unknown>,
    timeoutMs: number = PILOT_ACTION_TIMEOUT_MS,
  ): Promise<PilotActionOutcome> {
    const id = `${this.session}-${++this.actionSeq}`;
    return new Promise((resolve) => {
      const timer = setTimeout(() => this.settle(id, { ok: false, err: PILOT_NO_ANSWER }), timeoutMs);
      // Waiting before it is sent: a local pilot answers inside `send`.
      this.pending.set(id, { resolve, timer });
      const sent = this.send({ op: "action", name, src: this.src, sid: this.sid, id, ...(args && { args }) });
      if (!sent) this.settle(id, { ok: false, err: this.blocked ?? PILOT_NO_LINK });
    });
  }

  /** Settle the action an `action_result` frame answers. False for every other
   *  frame, which is the surface's to read. */
  answer(frame: unknown): boolean {
    const f = frame as { kind?: unknown; id?: unknown; ok?: unknown; err?: unknown } | null;
    if (typeof f !== "object" || f === null || f.kind !== "action_result") return false;
    if (typeof f.id === "string") {
      this.settle(f.id, typeof f.err === "string" ? { ok: f.ok === true, err: f.err } : { ok: f.ok === true });
    }
    return true;
  }

  /** Fail every action still waiting: its stream is gone. */
  failPending(err: string): void {
    for (const id of [...this.pending.keys()]) this.settle(id, { ok: false, err });
  }

  /** Whether `holder` is this page: by its session id, or by `src` where the
   *  pilot names no session. */
  holds(holder: PilotSessionHolder | null): boolean {
    if (holder === null) return false;
    return holder.session !== null ? holder.session === this.session : holder.src === this.src;
  }

  /** Whether leaving the stream now ends in the pilot's link-loss action:
   *  armed (or arm state unknown) with no RC transmitter declared, the pilot
   *  honours a `bye` only while another surface holds the stick session. */
  leaveEndsInLinkLoss(state: PilotLeaveState): boolean {
    return state.rcAbsent && state.armed !== false && (state.holder === null || this.holds(state.holder));
  }

  private send(frame: PilotRequestFrame): boolean {
    if (this.blocked !== null || this.sender === null) return false;
    return this.sender(this.target === null ? frame : { ...frame, target_device: this.target });
  }

  private settle(id: string, outcome: PilotActionOutcome): void {
    const waiting = this.pending.get(id);
    if (!waiting) return;
    this.pending.delete(id);
    clearTimeout(waiting.timer);
    waiting.resolve(outcome);
  }
}
