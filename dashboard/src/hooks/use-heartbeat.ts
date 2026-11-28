import { useQuery } from "@tanstack/react-query";

import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import type { AgentHeartbeat } from "@ados/web-shared/api/types.ts";

export const HEARTBEAT_POLL_MS = 5_000;

export function useHeartbeat() {
  return useQuery<AgentHeartbeat>({
    queryKey: ["agent-heartbeat"],
    queryFn: ({ signal }) => apiFetch<AgentHeartbeat>("/api/status", { signal }),
    refetchInterval: HEARTBEAT_POLL_MS,
  });
}
