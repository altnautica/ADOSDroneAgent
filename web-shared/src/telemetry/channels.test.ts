import { expect, it } from "vitest";

import { currentOutputs, reportedChannels } from "./channels";

it("drops the zero padding but keeps an absent channel between live ones", () => {
  expect(reportedChannels([1500, 0, 1100, 0, 0])).toEqual([1500, 0, 1100]);
  expect(reportedChannels(Array<number>(18).fill(0))).toEqual([]);
  expect(reportedChannels(null)).toEqual([]);
});

it("keeps an output that is not driven in its place", () => {
  expect(reportedChannels([1100, null, 1900, null])).toEqual([1100, null, 1900]);
});

it("shows no output of a port the flight controller stopped reporting", () => {
  const port = { port: 0, pwm_us: [1500], age_ms: 400 };
  expect(currentOutputs(port)).toEqual([1500]);
  expect(currentOutputs({ ...port, age_ms: 5000 })).toEqual([]);
});
