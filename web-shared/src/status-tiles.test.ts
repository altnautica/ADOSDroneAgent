import { describe, expect, it } from "vitest";

import { buildTiles, type TileInputs } from "./status-tiles";
import type { HardwareCheckItem, SetupStatus } from "./agent-api.generated";
import type { DashboardSnapshot } from "./api/types";

function snapshot(fcConnected: boolean): DashboardSnapshot {
  return {
    fc: { connected: fcConnected },
    node: { drone_id: "d1" },
  } as unknown as DashboardSnapshot;
}

function tile(inputs: Partial<TileInputs>, label: string) {
  const all = buildTiles({
    snapshot: undefined,
    status: undefined,
    fcVariant: null,
    fcReachable: null,
    remote: undefined,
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
    [true, false, "Paired", "Linked"],
    [true, true, "Paired", "Linked"],
    // unpaired, finalized → never claims paired
    [false, true, "—", "Unpaired"],
    [false, false, "—", "Unpaired"],
  ])("paired=%s finalized=%s reads %s / %s", (paired, fin, value, sub) => {
    const t = tile(
      { snapshot: snapshot(false), status: finalized(fin), pairing: { paired } },
      "PAIR",
    );
    expect(t.value).toBe(value);
    expect(t.sub).toBe(sub);
  });

  it("claims nothing before the pairing state is read", () => {
    const t = tile({ snapshot: snapshot(false), status: finalized(true) }, "PAIR");
    expect(t.value).toBe("—");
    expect(t.severity).toBe("idle");
  });
});

describe("REM tile", () => {
  const off = { enabled: false };

  it("reads the published HTTPS address when Tailscale serves the node", () => {
    const t = tile(
      { remote: { tailscale: { state: "running", url: "https://drone-1.example-tailnet.ts.net" }, cloudflare: off } },
      "REM",
    );
    expect([t.value, t.sub, t.severity, t.title]).toEqual(["Tailscale", "HTTPS", "ok", "https://drone-1.example-tailnet.ts.net"]);
  });

  it("warns while the tailnet admin has not approved the node", () => {
    const t = tile({ remote: { tailscale: { state: "waiting_approval", url: null }, cloudflare: off } }, "REM");
    expect(t.severity).toBe("warn");
  });

  it("reads off with neither Tailscale nor a tunnel, and claims nothing before the read", () => {
    expect(tile({ remote: { tailscale: { state: "absent", url: null }, cloudflare: off } }, "REM").value).toBe("Off");
    expect(tile({}, "REM").value).toBe("—");
  });
});

describe("FC tile (MSP)", () => {
  it("reads off when the variant persists but the FC is not reachable", () => {
    const t = tile({ snapshot: snapshot(false), fcVariant: "betaflight", fcReachable: false }, "FC");
    expect(t.value).toBe("Off");
    expect(t.severity).toBe("idle");
    expect(t.sub).toBe("betaflight · msp");
  });

  it("reads linked only when the FC is reachable", () => {
    const t = tile({ snapshot: snapshot(false), fcVariant: "inav", fcReachable: true }, "FC");
    expect(t.value).toBe("Linked");
    expect(t.severity).toBe("ok");
  });
});

describe("agent down", () => {
  it("dashes every tile whose source is not live", () => {
    const all = buildTiles({
      snapshot: undefined,
      status: undefined,
      fcVariant: undefined,
      fcReachable: undefined,
      remote: undefined,
      pairing: undefined,
    });
    for (const label of ["MAV", "PAIR", "VID"]) {
      const t = all.find((x) => x.label === label);
      expect([label, t?.value, t?.sub, t?.severity]).toEqual([label, "—", "—", "idle"]);
    }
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
