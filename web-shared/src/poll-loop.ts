// The self-scheduling poll every agent read runs on: the next request is
// scheduled only once the last one settled, so a slow agent never piles up
// requests, and the loop pauses while the page is hidden.

export interface PollLoopOptions {
  /** Stop ticking while the document is hidden (default true). */
  pauseWhenHidden?: boolean;
}

/** Run `run` now and then `intervalMs()` after each settled run. Returns stop,
 *  which also aborts a request in flight. */
export function pollLoop(
  run: (signal: AbortSignal) => Promise<void>,
  intervalMs: () => number,
  { pauseWhenHidden = true }: PollLoopOptions = {},
): () => void {
  const watched = pauseWhenHidden && typeof document !== "undefined" ? document : null;
  const controller = new AbortController();
  let cancelled = false;
  let inFlight = false;
  let pending = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const tick = async () => {
    pending = false;
    if (cancelled || watched?.hidden) return;
    inFlight = true;
    try {
      await run(controller.signal);
    } catch {
      // `run` records its own failure; the loop keeps its cadence.
    }
    inFlight = false;
    if (!cancelled) {
      pending = true;
      timer = setTimeout(tick, intervalMs());
    }
  };
  // Resume a loop the hidden page paused. A request in flight or a tick
  // already scheduled keeps the one chain; a quick hide/show never forks it.
  const onVisibility = () => {
    if (!watched?.hidden && !inFlight && !pending) void tick();
  };

  void tick();
  watched?.addEventListener("visibilitychange", onVisibility);
  return () => {
    cancelled = true;
    controller.abort();
    clearTimeout(timer);
    watched?.removeEventListener("visibilitychange", onVisibility);
  };
}
