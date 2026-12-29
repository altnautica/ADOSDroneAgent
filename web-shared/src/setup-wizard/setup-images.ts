// This surface's setup pictures: the cockpit spec's `setup-images/<key>.svg`,
// looked up by glob so the bundle carries exactly the files the spec ships.
// `strings.ts` is shared byte for byte with Mission Control, which bundles
// the pictures its own way; this module is the per-surface half it imports.

const IMAGE_URLS = import.meta.glob<string>("../cockpit-spec/setup-images/*.svg", {
  eager: true,
  query: "?url",
  import: "default",
});

/** The motor-order and control-surface pictures as markup, so the outputs step
 *  can mark the motor under test and the frame picker can fit them to a tile. */
const DRAWN_SVGS = import.meta.glob<string>("../cockpit-spec/setup-images/{motor_order,surfaces}_*.svg", {
  eager: true,
  query: "?raw",
  import: "default",
});

/** The fill for the motor under test (the warning token). */
export const MOTOR_MARK_COLOUR = "hsl(var(--warn))";

/** The bundled URL of `setup-images/<key>.svg`, or null when the spec has none. */
export function imageUrlFor(key: string): string | null {
  return IMAGE_URLS[`../cockpit-spec/setup-images/${key}.svg`] ?? null;
}

/** A motor-order or control-surface picture's markup, or null when `key` is neither. */
export function drawnSvg(key: string | null): string | null {
  if (!key) return null;
  return DRAWN_SVGS[`../cockpit-spec/setup-images/${key}.svg`] ?? null;
}
