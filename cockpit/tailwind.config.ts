import type { Config } from "tailwindcss";
import animate from "tailwindcss-animate";

import preset from "@ados/web-shared/tailwind-preset.cjs";

// Colours, radii, fonts and motion come from the shared brand preset (the
// generated design tokens); this file only declares where classes are used,
// the shared components included so their classes are not purged.
export default {
  presets: [preset],
  darkMode: ["selector", '[data-theme="dark"]'],
  content: ["./index.html", "./src/**/*.{ts,tsx}", "../web-shared/src/**/*.{ts,tsx}"],
  theme: {
    // Framed screens are read at arm's length on a small panel: the smallest
    // text step, the shared components' included, is 0.85 rem.
    extend: { fontSize: { xs: ["0.85rem", { lineHeight: "1.15rem" }] } },
  },
  plugins: [animate],
} satisfies Config;
