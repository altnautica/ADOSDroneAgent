// The pilot stream's client side. The stick sender keeps only the newest stick
// frame while the socket still holds unsent bytes: a slow link flies the latest
// stick, never a queue of old ones, and a release is never followed by an older
// stick. Actions settle once, by id, whatever happens to the stream.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  PILOT_ACTION_TIMEOUT_MS,
  PILOT_CLOSED,
  PILOT_NO_ANSWER,
  PILOT_NO_LINK,
  PilotClient,
  TARGET_REQUIRED,
  coalescingSender,
  newSessionId,
  readPilotLeaveState,
  type PilotOutboundFrame,
  type PilotSocket,
} from "./pilot-wire";

class FakeSocket implements PilotSocket {
  readyState = 1;
  bufferedAmount = 0;
  sent: PilotOutboundFrame[] = [];
  send(data: string): void {
    this.sent.push(JSON.parse(data) as PilotOutboundFrame);
  }
}

function input(seq: number): PilotOutboundFrame {
  return { op: "input", src: "mc", sid: "tab-1", session: 7, seq, t_ms: seq, axes: [0, seq / 10, 0, 0], buttons: 0 };
}

const seqs = (s: FakeSocket) => s.sent.map((f) => (f.op === "input" ? f.seq : f.op));

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe("the stick sender", () => {
  it("sends every stick frame while the socket buffer is empty", () => {
    const s = new FakeSocket();
    const send = coalescingSender(s);
    expect(send(input(1))).toBe(true);
    expect(send(input(2))).toBe(true);
    expect(seqs(s)).toEqual([1, 2]);
  });

  it("keeps only the newest stick frame while bytes are buffered, and sends it once drained", () => {
    const s = new FakeSocket();
    const send = coalescingSender(s);
    s.bufferedAmount = 512;
    for (let i = 1; i <= 5; i++) expect(send(input(i))).toBe(true);
    vi.advanceTimersByTime(50);
    expect(seqs(s)).toEqual([]);
    s.bufferedAmount = 0;
    vi.advanceTimersByTime(50);
    expect(seqs(s)).toEqual([5]);
    vi.advanceTimersByTime(200);
    expect(seqs(s)).toEqual([5]);
  });

  it("drops the waiting stick frame on a release, so no older stick flies after it", () => {
    const s = new FakeSocket();
    const send = coalescingSender(s);
    s.bufferedAmount = 64;
    send(input(1));
    send({ op: "release", src: "mc", sid: "tab-1", session: 7 });
    s.bufferedAmount = 0;
    vi.advanceTimersByTime(100);
    expect(seqs(s)).toEqual(["release"]);
  });

  it("never holds back an action", () => {
    const s = new FakeSocket();
    const send = coalescingSender(s);
    s.bufferedAmount = 64;
    send({ op: "action", name: "pause", src: "mc", sid: "tab-1", id: "a1" });
    send({ op: "action", name: "rth", src: "mc", sid: "tab-1", id: "a2" });
    expect(seqs(s)).toEqual(["action", "action"]);
  });

  it("refuses frames on a closed socket and drops the waiting one when it closes", () => {
    const s = new FakeSocket();
    const send = coalescingSender(s);
    s.bufferedAmount = 64;
    send(input(1));
    s.readyState = 3;
    s.bufferedAmount = 0;
    vi.advanceTimersByTime(100);
    expect(send(input(2))).toBe(false);
    expect(seqs(s)).toEqual([]);
  });
});

describe("ids", () => {
  it("names a session with a non-zero u32 and an instance with 32 hex digits", () => {
    for (let i = 0; i < 100; i++) {
      const id = newSessionId();
      expect(Number.isInteger(id) && id > 0 && id <= 0xffffffff).toBe(true);
    }
    expect(new PilotClient("mc").sid).toMatch(/^[0-9a-f]{32}$/);
    expect(new PilotClient("mc").sid).not.toBe(new PilotClient("mc").sid);
  });

  it("draws both without a secure random source", () => {
    vi.stubGlobal("crypto", undefined);
    try {
      const pilot = new PilotClient("mc");
      expect(pilot.session).toBeGreaterThan(0);
      expect(pilot.sid).toMatch(/^[0-9a-f]{32}$/);
      expect(pilot.sid).not.toBe("0".repeat(32));
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("actions", () => {
  /** A client on an open stream, with the frames it sent. */
  function open() {
    const pilot = new PilotClient("mc");
    const sent: Extract<PilotOutboundFrame, { op: "action" }>[] = [];
    pilot.attach((f) => {
      if (f.op === "action") sent.push(f);
      return true;
    });
    return { pilot, sent };
  }

  it("resolve with the answer that carries their id, in any order", async () => {
    const { pilot, sent } = open();
    const arm = pilot.action("arm");
    const pause = pilot.action("pause");
    pilot.answer({ kind: "action_result", name: "pause", id: sent[1].id, ok: true });
    pilot.answer({ kind: "action_result", name: "arm", id: sent[0].id, ok: false, err: "disarmed" });
    expect(await arm).toEqual({ ok: false, err: "disarmed" });
    expect(await pause).toEqual({ ok: true });
  });

  it("resolve when the pilot answers inside the send", async () => {
    const pilot = new PilotClient("mc");
    pilot.attach((f) => {
      if (f.op === "action") pilot.answer({ kind: "action_result", name: f.name, id: f.id, ok: true });
      return true;
    });
    expect(await pilot.action("land")).toEqual({ ok: true });
  });

  it("name why no answer came: no link, silence, or a closed stream", async () => {
    expect(await new PilotClient("mc").action("rth")).toEqual({ ok: false, err: PILOT_NO_LINK });
    const { pilot } = open();
    const silent = pilot.action("land");
    vi.advanceTimersByTime(PILOT_ACTION_TIMEOUT_MS);
    expect(await silent).toEqual({ ok: false, err: PILOT_NO_ANSWER });
    const cut = pilot.action("land");
    pilot.failPending(PILOT_CLOSED);
    expect(await cut).toEqual({ ok: false, err: PILOT_CLOSED });
  });

  it("leave every other frame to the surface", () => {
    const { pilot } = open();
    for (const frame of [{ kind: "pilot", data: {} }, null, "x", {}]) expect(pilot.answer(frame)).toBe(false);
  });
});

describe("the drone a frame is for", () => {
  function open(target: string | null) {
    const pilot = new PilotClient("mc");
    const sent: PilotOutboundFrame[] = [];
    pilot.target = target;
    pilot.attach((f) => {
      sent.push(f);
      return true;
    });
    return { pilot, sent };
  }
  function sendAll(pilot: PilotClient) {
    pilot.subscribe();
    pilot.input([0, 0, 0, 0], 0);
    pilot.release();
    pilot.take();
    pilot.heartbeat();
    pilot.bye();
    void pilot.action("pause");
  }

  it("is named on every frame of a ground station's stream", () => {
    const { pilot, sent } = open("drone-0007");
    sendAll(pilot);
    expect(sent.map((f) => [f.op, f.target_device])).toEqual(
      ["subscribe", "input", "release", "session.take", "hb", "bye", "action"].map((op) => [op, "drone-0007"]),
    );
  });

  it("is absent on a drone's own stream, which needs no subscribe", () => {
    const { pilot, sent } = open(null);
    sendAll(pilot);
    expect(sent.map((f) => f.op)).toEqual(["input", "release", "session.take", "hb", "bye", "action"]);
    expect(sent.some((f) => "target_device" in f)).toBe(false);
  });

  it("none to name: nothing is sent and an action says why", async () => {
    const { pilot, sent } = open(null);
    pilot.blocked = TARGET_REQUIRED;
    sendAll(pilot);
    expect(await pilot.action("arm")).toEqual({ ok: false, err: TARGET_REQUIRED });
    expect(sent).toEqual([]);
  });
});

describe("leaving the stream", () => {
  it("ends in the link-loss action only with no RC, not disarmed, and no other surface on the sticks", () => {
    const pilot = new PilotClient("mc");
    const ends = (data: Record<string, unknown>) => pilot.leaveEndsInLinkLoss(readPilotLeaveState(data));
    const flying = { armed: true, rc_receiver: "absent" };
    expect(ends(flying)).toBe(true);
    expect(ends({ rc_receiver: "absent" })).toBe(true);
    expect(ends({ ...flying, input_session: { src: "mc", session: pilot.session } })).toBe(true);
    expect(ends({ ...flying, input_session: { src: "mc" } })).toBe(true);
    expect(ends({ ...flying, input_session: { src: "mc", session: pilot.session + 1 } })).toBe(false);
    expect(ends({ ...flying, input_session: { src: "android", session: 9 } })).toBe(false);
    expect(ends({ ...flying, armed: false })).toBe(false);
    expect(ends({ armed: true, rc_receiver: "present" })).toBe(false);
  });
});
