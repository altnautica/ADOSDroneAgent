import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import {
  gnssBaseLabel,
  gnssFixLabel,
  loraSourceLabel,
  loraTransportLabel,
  serviceStateLabel,
  serviceStateTone,
  storageStateLabel,
  tempSensorLabel,
  uplinkKindLabel,
  videoStateLabel,
  wfbStateLabel,
} from "@ados/web-shared/state-labels.ts";
import { issueMessage } from "@/lib/validation-message";
import { nodeSubject } from "@ados/web-shared/enum-labels.ts";

const src = (rel: string) => readFileSync(path.resolve(__dirname, "..", rel), "utf8");

describe("state codes read as words", () => {
  it("names service, WFB, GNSS, video, storage and LoRa states", () => {
    expect(serviceStateLabel("activating")).toBe("Starting");
    expect(serviceStateLabel("ACTIVE")).toBe("Running");
    expect(wfbStateLabel("connected")).toBe("Connected");
    expect(gnssFixLabel("rtk_fixed")).toBe("RTK fixed");
    expect(gnssFixLabel("3d")).toBe("3D fix");
    expect(gnssBaseLabel("fixed")).toBe("Fixed");
    expect(videoStateLabel("no_camera")).toBe("No camera");
    expect(storageStateLabel("near_full")).toBe("Nearly full");
    expect(loraSourceLabel("network.regulatory.region")).toBe("from the country");
  });

  it("never echoes an unknown code", () => {
    for (const f of [serviceStateLabel, wfbStateLabel, gnssFixLabel, videoStateLabel, storageStateLabel]) {
      expect(f("weird_code")).toBe("Unrecognised");
    }
  });

  it("tones a unit on its way up as a warning, not an error", () => {
    expect(serviceStateTone("activating")).toBe("warn");
    expect(serviceStateTone("failed")).toBe("err");
  });

  it("routes every panel's state through the label maps", () => {
    expect(src("components/panels/services-panel.tsx")).toContain("serviceStateLabel(s.state)");
    expect(src("routes/diagnostics-route.tsx")).toContain("serviceStateLabel(svc.state)");
    const gnss = src("components/panels/gnss-panel.tsx");
    expect(gnss).toContain("gnssFixLabel(r.fix)");
    expect(gnss).toContain("gnssBaseLabel(g.base.state)");
    const lora = src("components/panels/lora-panel.tsx");
    expect(lora).toContain("loraSourceLabel(status.region.source)");
    expect(lora).not.toContain('r.rules.join(",")');
    expect(src("components/panels/video-panel.tsx")).toContain("wfbStateLabel(wfbState)");
    expect(src("../../web-shared/src/status-tiles.ts")).toContain("videoStateLabel(vState)");
    expect(src("routes/settings/capture-settings.tsx")).toContain("storageStateLabel(s.capture.state)");
  });
});

describe("form and node words", () => {
  it("names the field a schema check failed on, without the wire path", () => {
    expect(issueMessage({ path: ["board_override"] })).not.toContain("board_override");
    expect(src("routes/settings/advanced-settings.tsx")).toContain("setValidationError(issueMessage(first))");
    expect(src("routes/settings/advanced-settings.tsx")).not.toContain("first.path.join");
  });

  it("names the node in words", () => {
    expect(nodeSubject("ground_station")).toBe("ground station");
  });
});

describe("sensor, uplink and radio codes read as words", () => {
  it("names the temperature sensor, the uplink kind and the LoRa transport", () => {
    expect(tempSensorLabel("cpu_thermal")).toBe("CPU");
    expect(tempSensorLabel("gpu-thermal")).toBe("GPU");
    expect(tempSensorLabel("acpitz")).toBe("Board sensor");
    expect(uplinkKindLabel("eth")).toBe("Ethernet");
    expect(uplinkKindLabel("usb-tether")).toBe("USB tether");
    expect(uplinkKindLabel("wwan0")).toBe("Unrecognised");
    expect(loraTransportLabel("e22")).toBe("E22 module");
    expect(loraTransportLabel("meshtastic")).toBe("Meshtastic");
  });

  it("shows the words, not the codes, on the diagnostics, tiles, network and LoRa surfaces", () => {
    expect(src("routes/diagnostics-route.tsx")).toContain("tempSensorLabel(firstTemp[0])");
    const tiles = src("../../web-shared/src/status-tiles.ts");
    expect(tiles).toContain("uplinkKindLabel(");
    expect(src("components/panels/network-panel.tsx")).toContain("uplinkKindLabel(net.uplink_kind)");
    expect(src("components/panels/lora-panel.tsx")).toContain("loraTransportLabel(status.transport)");
  });
});
