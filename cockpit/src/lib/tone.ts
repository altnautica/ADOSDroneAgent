// The classes that paint the shared status tone (`@ados/web-shared/tone`).
// Text never relies on the colour alone: each caller pairs the tone with a
// word or an icon.

import type { Tone } from "@ados/web-shared/tone.ts";

/** The text colour class for a tone. */
export function toneClass(tone: Tone): string {
  switch (tone) {
    case "ok":
      return "text-ok";
    case "warn":
      return "text-warn";
    case "err":
      return "text-err";
    default:
      return "text-muted-foreground";
  }
}

/** The fill colour class for a tone (dots, bars). */
export function toneDotClass(tone: Tone): string {
  switch (tone) {
    case "ok":
      return "bg-ok";
    case "warn":
      return "bg-warn";
    case "err":
      return "bg-err";
    default:
      return "bg-muted-foreground";
  }
}
