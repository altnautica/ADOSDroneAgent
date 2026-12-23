// The Camera settings model: the picture size and codec the encoder sends, the
// legal clockwise rotations and the flip keys.

export const ROTATIONS = ["0", "90", "180", "270"] as const;
export type Rotation = (typeof ROTATIONS)[number];

export const ROTATION_HINT = {
  "0": "settings.camera.rotation0",
  "90": "settings.camera.rotation90",
  "180": "settings.camera.rotation180",
  "270": "settings.camera.rotation270",
} as const satisfies Record<Rotation, string>;

/** `video.camera` as the config carries it. */
export interface CameraBlock {
  source?: string;
  codec?: string;
  width?: number;
  height?: number;
  rotation?: number;
  hflip?: boolean;
  vflip?: boolean;
}

/** The one codec the encoder can send. */
export const ENCODER_CODEC = "h264";

const CODEC_WORD: Readonly<Record<string, string>> = { h264: "H.264", h265: "H.265", mjpeg: "MJPEG" };

/** A stored codec as it is written. */
export function codecLabel(codec: string): string {
  return Object.hasOwn(CODEC_WORD, codec) ? CODEC_WORD[codec] : codec;
}

const FRAME_SIZES = ["640x480", "1280x720", "1920x1080", "2560x1440", "3840x2160"] as const;

/** The stored picture size as `WxH`, or null while either side is unknown. */
export function frameSize(c: Pick<CameraBlock, "width" | "height">): string | null {
  return c.width && c.height ? `${c.width}x${c.height}` : null;
}

/** The sizes to offer: the common ones, and the stored one when it is another. */
export function frameSizeOptions(c: Pick<CameraBlock, "width" | "height">): readonly string[] {
  const now = frameSize(c);
  return now === null || (FRAME_SIZES as readonly string[]).includes(now) ? FRAME_SIZES : [now, ...FRAME_SIZES];
}

export function parseFrameSize(v: string): { width: number; height: number } | null {
  const m = /^(\d+)x(\d+)$/.exec(v);
  return m ? { width: Number(m[1]), height: Number(m[2]) } : null;
}

export const CAMERA_KEYS = {
  codec: "video.camera.codec",
  width: "video.camera.width",
  height: "video.camera.height",
  rotation: "video.camera.rotation",
  hflip: "video.camera.hflip",
  vflip: "video.camera.vflip",
} as const;

/** The stored rotation as one of the legal options, or null when the stored
 *  value is absent or not one of them (shown as unknown, never guessed). */
export function toRotation(v: unknown): Rotation | null {
  const s = typeof v === "number" || typeof v === "string" ? String(v) : null;
  return s !== null && (ROTATIONS as readonly string[]).includes(s) ? (s as Rotation) : null;
}

/** The rotation label: degrees. */
export function rotationLabel(r: string): string {
  return `${r}°`;
}
