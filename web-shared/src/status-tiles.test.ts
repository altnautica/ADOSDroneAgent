import { describe, expect, it } from "vitest";

import { buildTiles, type TileInputs } from "./status-tiles";
import type { HardwareCheckItem, SetupStatus } from "./agent-api.generated";
import type { DashboardSnapshot } from "./api/types";

function snapshot(fcConnected: boolean, pairingCode = "", mode = "cloud"): DashboardSnapshot {
  return {
    fc: { connected: fcConnected },
    cloud: { mode, drone_id: "d1", pairing_code: pairingCode },
  } as unknown as DashboardSnapshot;
}

function tile(inputs: Partial<TileInputs>, label: string) {
  const all = buildTiles({
    snapshot: undefined,
    status: undefined,
    fcVariant: null,
    fcReachable: null,
    pairing: undefined,
    ...inputs,
  });
  const t = all.find((x) => x.label === label);
  if (!t) throw new Error(`no ${label} tile`);
  return t;
}

describe("PAIR tile", () => {
  const finalized = (v: boolean) => ({ setup_finalized: v }) as SetupStatus;

  it.each([
    // paired, finalized → shows paired regardless of the wizard flag
    [true, false, "paired", "linked"],
    [true, true, "paired", "linked"],
    // unpaired, finalized → never claims paired
    [false, true, "—", "unpaired"],
    [false, false, "—", "unpaired"],
  ])("paired=%s finalized=%s reads %s / %s", (paired, fin, value, sub) => {
    const t = tile(
      { snapshot: snapshot(false), status: finalized(fin), pairing: { paired, pairing_code: null } },
      "PAIR",
    );
    expect(t.value).toBe(value);
    expect(t.sub).toBe(sub);
  });

  it("shows the code while unpaired", () => {
    const t = tile(
      { snapshot: snapshot(false), pairing: { paired: false, pairing_code: "ABC123" } },
      "PAIR",
    );
    expect(t.value).toBe("ABC123");
    expect(t.sub).toBe("code rotates");
  });

  it("claims nothing before the pairing state is read", () => {
    const t = tile({ snapshot: snapshot(false), status: finalized(true) }, "PAIR");
    expect(t.value).toBe("—");
    expect(t.severity).toBe("idle");
  });

  it("reads paired for a LAN-paired node in local mode", () => {
    const t = tile(
      { snapshot: snapshot(false, "", "local"), pairing: { paired: true, pairing_code: null } },
      "PAIR",
    );
    expect(t.value).toBe("paired");
    expect(t.severity).toBe("ok");
  });

  it("reads n/a for an unpaired node in local mode with no code", () => {
    const t = tile(
      { snapshot: snapshot(false, "", "local"), pairing: { paired: false, pairing_code: null } },
      "PAIR",
    );
    expect(t.value).toBe("n/a");
    expect(t.sub).toBe("local mode");
  });
});

describe("FC tile (MSP)", () => {
  it("reads off when the variant persists but the FC is not reachable", () => {
    const t = tile({ snapshot: snapshot(false), fcVariant: "betaflight", fcReachable: false }, "FC");
    expect(t.value).toBe("off");
    expect(t.severity).toBe("idle");
    expect(t.sub).toBe("betaflight · msp");
  });

  it("reads linked only when the FC is reachable", () => {
    const t = tile({ snapshot: snapshot(false), fcVariant: "inav", fcReachable: true }, "FC");
    expect(t.value).toBe("linked");
    expect(t.severity).toBe("ok");
  });
});

describe("agent down", () => {
  it("dashes every tile whose source is not live", () => {
    const all = buildTiles({ snapshot: undefined, status: undefined, fcVariant: undefined, fcReachable: undefined, pairing: undefined });
    for (const label of ["MAV", "PAIR", "VID"]) {
      const t = all.find((x) => x.label === label);
      expect([label, t?.value, t?.sub, t?.severity]).toEqual([label, "—", "—", "idle"]);
    }
  });

  it("does not let a live local cloud mode stand in for an unread pairing state", () => {
    const t = tile({ snapshot: snapshot(false, "", "local"), pairing: undefined }, "PAIR");
    expect([t.value, t.sub]).toEqual(["—", "—"]);
  });
});

describe("VID tile", () => {
  it("says no stream when the pipeline is ready but nothing flows", () => {
    const snap = (bitrate: number) =>
      ({ fc: { connected: false }, video: { state: "ready", bitrate_kbps: bitrate } }) as unknown as DashboardSnapshot;
    expect(tile({ snapshot: snap(0) }, "VID").value).toBe("No stream");
    expect(tile({ snapshot: snap(4000) }, "VID").value).not.toBe("No stream");
  });
});

describe("HW tile", () => {
  const item = (id: string, required: boolean, state: HardwareCheckItem["state"]): HardwareCheckItem => ({
    id,
    label: id,
    required,
    state,
    detail: "",
    fix_hint: "",
  });
  const status = (items: HardwareCheckItem[]) => ({ hardware_check: { items } }) as unknown as SetupStatus;

  it("counts required items and names the failing ones", () => {
    const t = tile({ status: status([item("fc", true, "ok"), item("radio", true, "missing"), item("gps", false, "warning")]) }, "HW");
    expect(t.value).toBe("1/2");
    expect(t.sub).toBe("radio");
    expect(t.severity).toBe("err");
  });

  it("reads scanning before any item arrives", () => {
    const t = tile({ status: status([]) }, "HW");
    expect(t.value).toBe("—");
    expect(t.severity).toBe("idle");
  });
});
