// Live values never outlive their source: a poll keeps its last `data` after a
// failed read, so a panel shows a value only while the read is not in error
// and its last success is at most two poll intervals old.

import type { Resource } from "../use-resource";

export interface QueryAge {
  isError: boolean;
  dataUpdatedAt: number;
}

export function isLive(q: QueryAge, intervalMs: number, nowMs: number): boolean {
  return !q.isError && q.dataUpdatedAt > 0 && nowMs - q.dataUpdatedAt <= 2 * intervalMs;
}

/** The query's data while live, else undefined (shown as a dash). */
export function liveData<T>(q: QueryAge & { data: T | undefined }, intervalMs: number, nowMs: number): T | undefined {
  return isLive(q, intervalMs, nowMs) ? q.data : undefined;
}

/** The same rule for a `useResource` read: its data while live, else null. */
export function liveResource<T>(
  r: Pick<Resource<T>, "data" | "dataUpdatedAt" | "stale">,
  intervalMs: number,
  nowMs: number,
): T | null {
  return isLive({ isError: r.stale, dataUpdatedAt: r.dataUpdatedAt }, intervalMs, nowMs) ? r.data : null;
}
