// The dashboard's one clock. Every freshness gate and countdown ages on the
// same tick, so a page full of panels updates once a second in one render. It
// stops while the page is hidden and reads the time again on return.

type Listener = () => void;

const listeners = new Set<Listener>();
let now = Date.now();
let timer: ReturnType<typeof setInterval> | null = null;

function tick(): void {
  now = Date.now();
  for (const listener of listeners) listener();
}

function schedule(): void {
  const run = listeners.size > 0 && !document.hidden;
  if (run && timer === null) {
    timer = setInterval(tick, 1_000);
    tick();
  } else if (!run && timer !== null) {
    clearInterval(timer);
    timer = null;
  }
}

/** Call `listener` on every tick until the returned function is called. */
export function subscribeSecond(listener: Listener): () => void {
  if (listeners.size === 0) document.addEventListener("visibilitychange", schedule);
  listeners.add(listener);
  schedule();
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) document.removeEventListener("visibilitychange", schedule);
    schedule();
  };
}

/** Wall-clock ms at the last tick. */
export function secondNow(): number {
  return now;
}
