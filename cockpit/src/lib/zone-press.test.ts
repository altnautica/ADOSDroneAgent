import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

import { pressOrExplain } from "@/lib/zone-press";
import { onToast, type ToastMessage } from "@ados/web-shared/api/toast.ts";

const src = (p: string) => readFileSync(path.resolve(__dirname, p), "utf8");
const LAYOUTS = "../components/feed/feed-layouts.tsx";
const BUTTON = "../components/feed/cockpit/zone-button.tsx";
const ZONES = [
  ...["cockpit-zones.tsx", "right-column.tsx", "gimbal-pad.tsx", "camera-settings-sheet.tsx", "zone-button.tsx"].map((f) => `../components/feed/cockpit/${f}`),
  LAYOUTS,
];

describe("an unavailable flight control explains itself on press", () => {
  it("shows the reason in the cockpit toast and does not run", () => {
    const seen: ToastMessage[] = [];
    const off = onToast((t) => seen.push(t));
    let ran = 0;
    pressOrExplain("On the ground", () => (ran += 1));
    pressOrExplain(null, () => (ran += 1));
    off();
    expect(ran).toBe(1);
    expect(seen.map((t) => t.message)).toEqual(["On the ground"]);
  });

  it("the column controls use aria-disabled, never the native disabled attribute", () => {
    for (const f of ZONES) {
      const s = src(f);
      expect(s, f).not.toMatch(/\sdisabled=\{/);
      expect(s, f).not.toMatch(/[\s"](?<!aria-)disabled:opacity/);
    }
    expect(src(BUTTON)).toMatch(/aria-disabled=\{/);
  });

  it("draws no hard-coded flight-screen words in the zones (all via specText)", () => {
    for (const f of ZONES) {
      const s = src(f);
      expect(s, f).not.toMatch(/(aria-label|label|title)="[A-Z][a-z]/);
      expect(s, f).not.toMatch(/(aria-label|label|title)=\{`[A-Z][a-z]/);
      expect(s, f).not.toMatch(/: "(Map|Attitude|Obstacles)"/);
    }
  });

  it("the skill confirm sheet and the skill picker draw no hard-coded words", () => {
    for (const f of ["../components/feed/skill-confirm-sheet.tsx", "../components/feed/skill-picker/skill-picker.tsx"]) {
      const s = src(f);
      expect(s, f).not.toMatch(/(aria-label|label|title|Label)="[A-Z][a-z]/);
      expect(s, f).not.toMatch(/(aria-label|label|title|Label)=\{`/);
      expect(s, f).not.toMatch(/label: "[A-Z][a-z]/);
      expect(s, f).not.toMatch(/`Hold to confirm|"Gamepad: hold|Takeoff altitude|takeoff altitude/);
    }
    const sheet = src("../components/feed/skill-confirm-sheet.tsx");
    for (const key of ["confirm.hold_to_confirm", "setup.confirm.hold", "setup.action.cancel", "confirm.input_hint_panel", "stop.input_hint", "flow.launch.alt_m"]) {
      expect(sheet, key).toContain(`"${key}"`);
    }
  });

  it("the follow controls, follow range and on-screen sticks take their words from the spec", () => {
    const files = [
      "../components/feed/follow-rail.tsx",
      "../components/feed/follow-range-panel.tsx",
      "../components/feed/follow-chrome.tsx",
      "../components/feed/onscreen-sticks.tsx",
      "./follow-panel.ts",
      "../components/feed/pip-inset.tsx",
    ];
    for (const f of files) {
      const s = src(f);
      expect(s, f).not.toMatch(/"(Follow range|Follow controls|Follow target|Stop tracking|More controls|Left on-screen stick|Right on-screen stick)"/);
      expect(s, f).not.toMatch(/"(FOLLOW|REC|MORE|STALE|IDLE|HOLD|LOST|GND|BOX|LIDAR|SMART|STRICT)"/);
      expect(s, f).not.toMatch(/`(DEP|BRG|LAT) /);
      expect(s, f).not.toMatch(/"Recording did not (start|stop)"/);
      expect(s, f).not.toMatch(/TRACKING ×|Swap cameras|Swap \$\{/);
    }
  });

  it("the map view's video card swaps video and map with the spec label", () => {
    expect(src(LAYOUTS)).toMatch(/specText\("cockpit\.pip\.swap"\)/);
  });
});
