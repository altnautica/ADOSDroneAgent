// The owner a window names on its vision leases (depth and surfaces demand,
// detection demand, the video hero hold). The agent keeps one lease per owner,
// so every window needs its own: two windows that shared one name would drop
// each other's lease when one of them released it (closing a view sends
// hold 0). Each app binds one id per page load.

/** `<surface>:<8 hex>` from a random source. */
export function makeLeaseOwner(surface: string, random: () => number = Math.random): string {
  let hex = "";
  for (let i = 0; i < 8; i++) hex += Math.floor(random() * 16).toString(16);
  return `${surface}:${hex}`;
}
