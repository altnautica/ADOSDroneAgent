import { expect, it } from "vitest";

import type { BfCliSession } from "./bf-cli";
import { BfCliSettings } from "./bf-cli-settings";
import { draftsAfterPartialSave } from "./setting-draft";

/** A CLI that refuses `set` of the named settings and records every command. */
function cli(refused: string[]) {
  const ran: string[] = [];
  const session = {
    enter: async () => "",
    exit: async () => {},
    run: async (cmd: string) => {
      ran.push(cmd);
      return refused.some((n) => cmd.startsWith(`set ${n} `)) ? "Invalid value" : "";
    },
  } as unknown as BfCliSession;
  return { ran, settings: new BfCliSettings(session) };
}

const changes = [
  { name: "a", value: "1" },
  { name: "b", value: "2" },
];

it("says the rest was saved when some settings are rejected, and names those", async () => {
  const { ran, settings } = cli(["b"]);
  const res = await settings.applySettings(changes, { persist: true });
  expect(ran).toContain("save noreboot");
  expect(res).toMatchObject({ success: false, rejected: ["b"] });
  expect(res.message).toBe("Saved, except these the flight controller rejected: b");
  expect([...draftsAfterPartialSave(new Map([["a", "1"], ["b", "2"]]), res.rejected ?? []).keys()]).toEqual(["b"]);
});

it("saves nothing when every setting is rejected", async () => {
  const { ran, settings } = cli(["a", "b"]);
  const res = await settings.applySettings(changes, { persist: true });
  expect(ran).not.toContain("save noreboot");
  expect(res.rejected).toBeUndefined();
  expect(res.message).toBe("Rejected: a, b");
});
