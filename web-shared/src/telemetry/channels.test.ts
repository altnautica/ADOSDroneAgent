import { expect, it } from "vitest";

import { reportedChannels } from "./channels";

it("drops the zero padding but keeps an absent channel between live ones", () => {
  expect(reportedChannels([1500, 0, 1100, 0, 0])).toEqual([1500, 0, 1100]);
  expect(reportedChannels(Array<number>(18).fill(0))).toEqual([]);
  expect(reportedChannels(null)).toEqual([]);
});
