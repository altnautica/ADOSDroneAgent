// A request with a deadline: a node that goes silent mid-request fails the
// request instead of holding its caller (a poll, a dial, a ticket mint) until
// the browser gives up. No imports: Mission Control carries a byte copy for the
// shared WHEP session.

/** Run `request` with a signal that aborts when `outer` does, or after `ms`
 *  with a `TimeoutError`. The deadline covers everything `request` awaits. */
export async function withDeadline<T>(
  ms: number,
  outer: AbortSignal | undefined,
  request: (signal: AbortSignal) => Promise<T>,
): Promise<T> {
  const ac = new AbortController();
  const forward = () => ac.abort(outer?.reason);
  if (outer?.aborted) forward();
  else outer?.addEventListener("abort", forward, { once: true });
  const timer = setTimeout(() => ac.abort(new DOMException(`No answer within ${ms / 1000} s`, "TimeoutError")), ms);
  try {
    return await request(ac.signal);
  } finally {
    clearTimeout(timer);
    outer?.removeEventListener("abort", forward);
  }
}
