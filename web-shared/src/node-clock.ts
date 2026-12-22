// The node's clock as this browser sees it. A board with no clock battery can be
// months off, so an age or a countdown over a time the node stamped is taken
// against the node's own clock, read from the `Date` header of its responses.

/** `Date` carries whole seconds: a smaller difference is not a real one. */
const MIN_OFFSET_MS = 2000;

/** Node time less browser time (ms). */
let offsetMs = 0;

/** Take the node's time from one of its responses. */
export function noteNodeTime(res: Pick<Response, "headers">): void {
  const node = Date.parse(res.headers?.get("date") ?? "");
  if (!Number.isFinite(node)) return;
  const off = node - Date.now();
  offsetMs = Math.abs(off) > MIN_OFFSET_MS ? off : 0;
}

/** A browser epoch time (ms) on the node's clock. */
export function toNodeMs(browserMs: number): number {
  return browserMs + offsetMs;
}

/** Now on the node's clock (epoch ms). */
export function nodeNowMs(): number {
  return toNodeMs(Date.now());
}

/** A node unix time (s) on this browser's clock. */
export function fromNodeUnix(nodeUnix: number): number {
  return nodeUnix - offsetMs / 1000;
}
