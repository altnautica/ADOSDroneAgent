import type { Resource } from "@ados/web-shared/use-resource.ts";

import { useNow } from "./use-now";

/** A read's data while its last answer is at most two poll intervals old, else
 *  null. One failed poll only marks the screen stale; the readings go once a
 *  second poll in a row has not answered. */
export function useLive<T>(r: Pick<Resource<T>, "data" | "dataUpdatedAt">, intervalMs: number): T | null {
  const now = useNow(1000);
  return now - r.dataUpdatedAt <= 2 * intervalMs ? r.data : null;
}
