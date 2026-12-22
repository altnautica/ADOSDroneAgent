import { expect, it } from "vitest";

import { MspRefusedError, type MspSerialQueue } from "./serial-queue";
import { SettingsClient } from "./settings-client";

/** A queue whose FC fails every request with `error`. */
const failing = (error: Error) => ({ send: () => Promise.reject(error) }) as unknown as MspSerialQueue;

it("reports a settings read the link cut short instead of an empty list", async () => {
  await expect(new SettingsClient(failing(new Error("MSP timeout"))).enumerateAllSettings()).rejects.toThrow("timeout");
});

it("reports a flight controller that refuses the settings read", async () => {
  await expect(new SettingsClient(failing(new MspRefusedError(0x1007))).enumerateAllSettings()).rejects.toThrow("MSP error");
});
