// A self-scheduling poll for one agent read. On a failed poll it keeps the
// last snapshot and flips `stale`, so a surface dims honestly rather than
// blanking or fabricating. A slow poll never overlaps the next, polling pauses
// while the document is hidden, and `refresh()` fires an immediate re-poll
// (after a write, so the screen shows the agent's real state).

import { useCallback, useEffect, useRef, useState } from "react";

import { ApiError } from "./api-fetch";
import { pollLoop } from "./poll-loop";

export interface Resource<T> {
  data: T | null;
  /** Wall-clock ms of the last successful poll; 0 before the first. */
  dataUpdatedAt: number;
  error: string | null;
  /** True once at least one poll has settled (success or failure). */
  ready: boolean;
  /** True when the most recent poll failed (the snapshot may be old). */
  stale: boolean;
  /** HTTP status of the last failure when it was an ApiError, else null. */
  status: number | null;
  refresh: () => void;
}

export interface ResourceHooks {
  /** Told about every poll outcome (status null on success or a network fault). */
  report?: (status: number | null, ok: boolean) => void;
  /** Maps the requested interval to the one actually used (e.g. back off
   *  while the node refuses requests). */
  intervalFor?: (baseMs: number) => number;
}

let hooks: ResourceHooks = {};

/** App-level wiring for every `useResource` poll. */
export function configureResource(next: ResourceHooks): void {
  hooks = next;
}

export interface ResourceOptions {
  enabled?: boolean;
  pauseWhenHidden?: boolean;
}

export function useResource<T>(
  fetcher: (signal: AbortSignal) => Promise<T>,
  intervalMs = 1500,
  { enabled = true, pauseWhenHidden = true }: ResourceOptions = {},
): Resource<T> {
  const [state, setState] = useState<Omit<Resource<T>, "refresh">>({
    data: null,
    dataUpdatedAt: 0,
    error: null,
    ready: false,
    stale: false,
    status: null,
  });
  const fetcherRef = useRef(fetcher);
  fetcherRef.current = fetcher;
  const [nonce, setNonce] = useState(0);
  const refresh = useCallback(() => setNonce((n) => n + 1), []);

  useEffect(() => {
    if (!enabled) return;
    return pollLoop(
      async (signal) => {
        try {
          const data = await fetcherRef.current(signal);
          if (signal.aborted) return;
          hooks.report?.(null, true);
          setState({ data, dataUpdatedAt: Date.now(), error: null, ready: true, stale: false, status: null });
        } catch (err) {
          if (signal.aborted) return;
          const status = err instanceof ApiError ? err.status : null;
          hooks.report?.(status, false);
          setState((prev) => ({
            data: prev.data,
            dataUpdatedAt: prev.dataUpdatedAt,
            error: err instanceof Error ? err.message : String(err),
            ready: true,
            stale: true,
            status,
          }));
        }
      },
      () => (hooks.intervalFor ? hooks.intervalFor(intervalMs) : intervalMs),
      { pauseWhenHidden },
    );
  }, [intervalMs, nonce, enabled, pauseWhenHidden]);

  return { ...state, refresh };
}
