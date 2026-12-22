import { useSyncExternalStore } from "react";

import { secondNow, subscribeSecond } from "@/lib/second-ticker";

/** Wall-clock now (the clock react-query stamps `dataUpdatedAt` with), re-read
 *  every second on the ticker every reader shares. */
export function useNow(): number {
  return useSyncExternalStore(subscribeSecond, secondNow, secondNow);
}
