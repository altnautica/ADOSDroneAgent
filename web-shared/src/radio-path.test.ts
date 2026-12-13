import type { TFunction } from "i18next";
import { describe, expect, it } from "vitest";

import en from "./locales/en.json";
import { radioPathLabel } from "./radio-path.ts";

// The English strings with `{{var}}` filled, as i18next renders them.
const t = ((key: string, vars?: Record<string, string>) => {
  const raw = key.split(".").reduce<unknown>((o, k) => (o as Record<string, unknown>)?.[k], en);
  return String(raw).replace(/\{\{(\w+)\}\}/g, (_, v: string) => vars?.[v] ?? "");
}) as unknown as TFunction;

describe("radioPathLabel", () => {
  it("is absent until the radio reports a path", () => {
    expect(radioPathLabel(t, null)).toBeNull();
    expect(radioPathLabel(t, { backend: null })).toBeNull();
  });

  it("names the kernel driver", () => {
    expect(radioPathLabel(t, { backend: "kernel" })).toBe("kernel driver");
  });

  it("names the userspace driver with its version and last retune", () => {
    expect(radioPathLabel(t, { backend: "userspace", radiod_version: "0.3.1", hop_us_last: 2400 })).toBe(
      "userspace driver 0.3.1 · 2.4 ms retune",
    );
    expect(radioPathLabel(t, { backend: "userspace" })).toBe("userspace driver");
  });
});
