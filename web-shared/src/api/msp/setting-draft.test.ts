import { expect, it } from "vitest";

import { draftOutsideRange } from "./setting-draft";

it("refuses a cleared field, which would be written as 0", () => {
  const range = { min: 0, max: 200 };
  expect(draftOutsideRange("", range)).toBe(true);
  expect(draftOutsideRange("  ", range)).toBe(true);
  expect(draftOutsideRange("abc", range)).toBe(true);
  expect(draftOutsideRange("201", range)).toBe(true);
  expect(draftOutsideRange("0", range)).toBe(false);
});

it("leaves a setting with no range to the flight controller", () => {
  expect(draftOutsideRange("", undefined)).toBe(false);
});
