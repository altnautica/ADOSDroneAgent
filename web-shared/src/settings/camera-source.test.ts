import { describe, expect, it } from "vitest";

import { CAMERA_SOURCE_HINTS, cameraSourceOptions, isOtherSource } from "./camera-source";

const cam = (devicePath: string, label: string) => ({ devicePath, label });

describe("camera source picker", () => {
  it("lists each detected device path once, labelled with its name", () => {
    const opts = cameraSourceOptions([cam("/dev/video0", "USB Camera"), cam("/dev/video0", "dup"), cam("", "no path"), cam("/dev/video2", "")]);
    expect(opts.slice(CAMERA_SOURCE_HINTS.length)).toEqual([
      { value: "/dev/video0", label: "USB Camera · /dev/video0" },
      { value: "/dev/video2", label: "/dev/video2" },
    ]);
  });

  it("keeps a path the scan does not list as free text", () => {
    const opts = cameraSourceOptions([cam("/dev/video0", "A")]);
    expect(isOtherSource("/dev/video0", opts)).toBe(false);
    expect(isOtherSource("rtsp://cam/stream", opts)).toBe(true);
    expect(isOtherSource("", opts)).toBe(false);
  });

  it("offers the stock csi and usb hints, so a stock value is picked rather than typed", () => {
    expect(CAMERA_SOURCE_HINTS).toEqual(["csi", "usb"]);
    const opts = cameraSourceOptions([cam("/dev/video0", "A")]);
    expect(opts.map((o) => o.value)).toEqual(["csi", "usb", "/dev/video0"]);
    expect(isOtherSource("csi", opts)).toBe(false);
    expect(isOtherSource("usb", cameraSourceOptions([]))).toBe(false);
    for (const o of opts.slice(0, 2)) expect(o.label).not.toBe(o.value);
  });
});
