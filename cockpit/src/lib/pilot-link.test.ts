// The cockpit's pilot client frames against the agent's shared fixture
// (`crates/ados-control/tests/fixtures/pilot-requests.json`), which the pilot
// stream's own surface-frame decoder is tested with. A frame here that drifts
// from the fixture is one the agent would refuse or misread.

import { readFileSync } from "node:fs";
import path from "node:path";

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import {
  connectPilotLink,
  PILOT_SID,
  pilotLinkSource,
  releasePilotInput,
  sendPilotAction,
  sendPilotInput,
  takePilotSession,
  usePilotLinkStore,
} from "@/lib/pilot-link";

vi.mock("@ados/web-shared/ws-ticket-mint.ts", () => ({ mintWsTicket: async () => null }));

const FIXTURE = path.resolve(__dirname, "../../../crates/ados-control/tests/fixtures/pilot-requests.json");
const shared = JSON.parse(readFileSync(FIXTURE, "utf8")) as Record<string, Record<string, unknown>>;

const sent: Record<string, unknown>[] = [];
let live: FakeSocket;
class FakeSocket {
  static OPEN = 1;
  readyState = 1;
  bufferedAmount = 0;
  onopen: (() => void) | null = null;
  onmessage: unknown = null;
  onclose: (() => void) | null = null;
  onerror: unknown = null;
  constructor() {
    // eslint-disable-next-line @typescript-eslint/no-this-alias
    live = this;
    queueMicrotask(() => this.onopen?.());
  }
  send(text: string): void {
    sent.push(JSON.parse(text));
  }
  close(): void {}
}

const link = { connectPilotLink, releasePilotInput, sendPilotAction, sendPilotInput, takePilotSession, usePilotLinkStore };
let disconnect: () => void;

/** The fixture frame as this surface would send it: its `src`, and its own
 *  values for the per-sample fields (session, seq, clock, action id). */
function expected(name: string, frame: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = { ...shared[name], src: "cockpit", sid: PILOT_SID };
  for (const k of ["session", "seq", "t_ms", "id"]) if (k in out) out[k] = frame[k];
  return out;
}

const last = () => sent[sent.length - 1];

beforeAll(async () => {
  vi.stubGlobal("window", { addEventListener: () => {}, removeEventListener: () => {} });
  vi.stubGlobal("location", { protocol: "http:", host: "drone.local" });
  vi.stubGlobal("WebSocket", FakeSocket);
  disconnect = link.connectPilotLink("cockpit");
  await vi.waitFor(() => expect(link.usePilotLinkStore.getState().link).toBe("connected"));
});

afterAll(() => {
  disconnect();
  vi.unstubAllGlobals();
});

describe("cockpit pilot frames match the agent fixture", () => {
  it("input", () => {
    const { axes, buttons } = shared.input as { axes: [number, number, number, number]; buttons: number };
    expect(link.sendPilotInput(axes, buttons)).toBe(true);
    const f = last();
    expect(typeof f.session).toBe("number");
    expect(typeof f.seq).toBe("number");
    expect(typeof f.t_ms).toBe("number");
    expect(f).toEqual(expected("input", f));
  });

  it("release", () => {
    link.releasePilotInput();
    expect(last()).toEqual(expected("release", last()));
  });

  it("session.take", () => {
    link.takePilotSession();
    expect(last()).toEqual(expected("session_take", last()));
  });

  it("action", () => {
    const a = shared.action as { name: string; args: Record<string, unknown> };
    void link.sendPilotAction(a.name, a.args);
    const f = last();
    expect(typeof f.id).toBe("string");
    expect(f).toEqual(expected("action", f));
  });

  it("hb", async () => {
    vi.useFakeTimers();
    try {
      const d = link.connectPilotLink("cockpit");
      await vi.advanceTimersByTimeAsync(5000);
      d();
    } finally {
      vi.useRealTimers();
    }
    const hb = sent.find((f) => f.op === "hb");
    expect(hb).toEqual(expected("hb", hb!));
    // Closing the link says goodbye, after releasing the sticks.
    expect(sent.slice(-2).map((f) => f.op)).toEqual(["release", "bye"]);
    expect(last()).toEqual(expected("bye", last()));
  });

  it("every frame carries this page's one instance id", () => {
    expect(PILOT_SID).toMatch(/^[0-9a-f]{32}$/);
    expect(sent.every((f) => f.sid === PILOT_SID)).toBe(true);
  });
});

describe("a pilot link that closes", () => {
  it("fails a waiting action at once", async () => {
    const close = link.connectPilotLink("cockpit");
    await vi.waitFor(() => expect(link.usePilotLinkStore.getState().link).toBe("connected"));
    const result = link.sendPilotAction("pause");
    live.onclose?.();
    await expect(result).resolves.toEqual({ ok: false, err: "closed" });
    close();
  });
});

describe("on a ground station with several drones", () => {
  it("asks for the selected drone's state, names it on every frame, and says goodbye to it", async () => {
    sent.length = 0;
    const close = link.connectPilotLink("kiosk", { deviceId: "drone-0002", block: null });
    await vi.waitFor(() => expect(link.usePilotLinkStore.getState().link).toBe("connected"));
    link.sendPilotInput([0, 0, 0, 0], 0);
    void link.sendPilotAction("pause");
    close();
    expect(sent.map((f) => f.op)).toEqual(["subscribe", "input", "action", "release", "bye"]);
    expect(sent.every((f) => f.target_device === "drone-0002")).toBe(true);
  });

  it("sends nothing while no drone is chosen, and an action says why", async () => {
    sent.length = 0;
    const close = link.connectPilotLink("kiosk", { deviceId: null, block: "target_required" });
    await vi.waitFor(() => expect(link.usePilotLinkStore.getState().link).toBe("connected"));
    expect(link.sendPilotInput([0, 0, 0, 0], 0)).toBe(false);
    await expect(link.sendPilotAction("arm")).resolves.toEqual({ ok: false, err: "target_required" });
    close();
    expect(sent).toEqual([]);
  });
});

describe("sticks on a slow link", () => {
  const inputs = () => sent.filter((f) => f.op === "input").map((f) => (f.axes as number[])[0]);
  let close: () => void;

  beforeEach(async () => {
    close = link.connectPilotLink("cockpit");
    await vi.waitFor(() => expect(link.usePilotLinkStore.getState().link).toBe("connected"));
    sent.length = 0;
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
    close();
  });

  it("fly the newest sample once the socket drains, never the queue behind it", () => {
    live.bufferedAmount = 512;
    for (const roll of [0.1, 0.2, 0.3]) link.sendPilotInput([roll, 0, 0, 0], 0);
    vi.advanceTimersByTime(50);
    expect(inputs()).toEqual([]);
    live.bufferedAmount = 0;
    vi.advanceTimersByTime(50);
    expect(inputs()).toEqual([0.3]);
  });

  it("are dropped by a release, which goes out at once", () => {
    live.bufferedAmount = 512;
    link.sendPilotInput([0.5, 0, 0, 0], 0);
    link.releasePilotInput();
    expect(last().op).toBe("release");
    live.bufferedAmount = 0;
    vi.advanceTimersByTime(100);
    expect(inputs()).toEqual([]);
  });
});

describe("which surface the Feed opens the pilot link as", () => {
  it("demo mode opens none, so live frames never mix with the demo's", () => {
    expect(pilotLinkSource({ flies: true, groundStation: false, kiosk: false, demo: true })).toBeNull();
    expect(pilotLinkSource({ flies: true, groundStation: true, kiosk: true, demo: true })).toBeNull();
  });

  it("a node that flies opens it, a kiosk ground station as the kiosk", () => {
    expect(pilotLinkSource({ flies: true, groundStation: false, kiosk: false, demo: false })).toBe("cockpit");
    expect(pilotLinkSource({ flies: true, groundStation: true, kiosk: true, demo: false })).toBe("kiosk");
    expect(pilotLinkSource({ flies: true, groundStation: false, kiosk: true, demo: false })).toBe("cockpit");
    expect(pilotLinkSource({ flies: false, groundStation: false, kiosk: false, demo: false })).toBeNull();
  });
});
