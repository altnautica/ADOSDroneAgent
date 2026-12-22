import { describe, expect, it } from "vitest";

import { withCurrentPosition } from "./position";

const position = { lat: 12.9, lon: 77.6, alt_rel: 40, heading: 90 };
const snapshot = { position, home_distance: 120, gps: { fix_type: 3 }, armed: true };

describe("withCurrentPosition", () => {
  it("keeps a position up to 5 s old", () => {
    expect(withCurrentPosition({ ...snapshot, position_age_ms: 5000 }).position).toEqual(position);
  });

  it("drops a frozen position and the home distance measured from it, and nothing else", () => {
    const out = withCurrentPosition({ ...snapshot, position_age_ms: 5001 });
    expect(out.position).toBeUndefined();
    expect(out.home_distance).toBeNull();
    expect(out.armed).toBe(true);
  });

  it("reads no age as no position ever sent", () => {
    expect(withCurrentPosition({ ...snapshot, position_age_ms: null }).position).toBeUndefined();
  });

  it("keeps the home distance measured from the local position without a GNSS fix", () => {
    expect(withCurrentPosition({ ...snapshot, gps: { fix_type: 0 }, position_age_ms: null }).home_distance).toBe(120);
  });
});
