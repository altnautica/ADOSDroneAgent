import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  AIRCRAFT_SETUP_SCREEN_ID,
  clearPendingSetupStep,
  loadOfferedUids,
  markSetupOffered,
  openAircraftSetup,
  pendingSetupStep,
  SETUP_OFFERED_KEY,
  setupOfferUid,
} from "@/lib/aircraft-setup";
import { useNavStore } from "@/stores/nav-store";
import type { SetupStatus, Wizard } from "@ados/web-shared/setup-wizard/types.ts";

const mem = new Map<string, string>();
vi.stubGlobal("localStorage", {
  getItem: (k: string) => mem.get(k) ?? null,
  setItem: (k: string, v: string) => void mem.set(k, v),
  removeItem: (k: string) => void mem.delete(k),
});

function wizard(state: Wizard["state"]): Wizard {
  return { id: "ground", state, available: true, blockers: [], completed_at: null, steps: [] };
}

function status(uid: string | null, wizards: Wizard[]): SetupStatus {
  return { uid, firmware: null, firmware_version: null, vehicle_class: null, running: null, wizards, report: null, revert: null };
}

beforeEach(() => mem.clear());

describe("aircraft setup offer", () => {
  it("offers an identified FC whose ground wizard is not done, once per uid", () => {
    const s = status("fc-1", [wizard("not_started")]);
    expect(setupOfferUid(s, [], false)).toBe("fc-1");
    expect(setupOfferUid(s, ["fc-1"], false)).toBeNull();
    // A different FC on the same device is offered again.
    expect(setupOfferUid(status("fc-2", []), ["fc-1"], false)).toBe("fc-2");
  });

  it("never offers a set-up FC, an unidentified one, or in the air", () => {
    expect(setupOfferUid(status("fc-1", [wizard("done")]), [], false)).toBeNull();
    expect(setupOfferUid(status(null, []), [], false)).toBeNull();
    expect(setupOfferUid(null, [], false)).toBeNull();
    expect(setupOfferUid(status("fc-1", []), [], true)).toBeNull();
  });

  it("remembers the offered uids per device", () => {
    expect(loadOfferedUids()).toEqual([]);
    markSetupOffered("fc-1");
    markSetupOffered("fc-1");
    markSetupOffered("fc-2");
    expect(JSON.parse(mem.get(SETUP_OFFERED_KEY) ?? "[]")).toEqual(["fc-1", "fc-2"]);
    expect(loadOfferedUids()).toEqual(["fc-1", "fc-2"]);
    mem.set(SETUP_OFFERED_KEY, "not json");
    expect(loadOfferedUids()).toEqual([]);
  });
});

describe("aircraft setup offer text", () => {
  it("uses the spec's setup banner strings", async () => {
    const { default: strings } = await import("@ados/web-shared/cockpit-spec/setup-strings.json");
    const s = (strings as { strings: Record<string, string> }).strings;
    expect(s["setup.banner.title"]).toBe("Set up this aircraft");
    expect(s["setup.banner.open"]).toBe("Open");
    expect(s["setup.banner.later"]).toBe("Later");
  });
});

describe("opening Aircraft setup at a step", () => {
  it("leaves the step pending for the screen until it is handled", () => {
    openAircraftSetup("ados_profile");
    const stack = useNavStore.getState().detailStack;
    expect(stack[stack.length - 1]).toBe(AIRCRAFT_SETUP_SCREEN_ID);
    const req = pendingSetupStep();
    expect(req?.step).toBe("ados_profile");
    clearPendingSetupStep(req!.seq);
    expect(pendingSetupStep()).toBeNull();
  });

  it("gives each open a new request, also when the screen is already on top", () => {
    openAircraftSetup("frame");
    const first = pendingSetupStep()!;
    const depth = useNavStore.getState().detailStack.length;
    openAircraftSetup("ados_profile");
    const second = pendingSetupStep()!;
    expect(useNavStore.getState().detailStack.length).toBe(depth);
    expect(second.step).toBe("ados_profile");
    expect(second.seq).not.toBe(first.seq);
    // A late clear of the older request leaves the newer one.
    clearPendingSetupStep(first.seq);
    expect(pendingSetupStep()).toEqual(second);
  });

  it("an open without a step clears a step left pending", () => {
    openAircraftSetup("frame");
    openAircraftSetup();
    expect(pendingSetupStep()).toBeNull();
  });
});
