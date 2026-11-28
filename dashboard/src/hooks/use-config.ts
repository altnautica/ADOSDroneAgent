import { useQuery } from "@tanstack/react-query";

import type { AgentConfig } from "@ados/web-shared/api/types.ts";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";

export function useConfig() {
  return useQuery<AgentConfig>({
    queryKey: ["config"],
    queryFn: () => apiFetch<AgentConfig>("/api/config"),
    staleTime: 30_000,
    refetchOnWindowFocus: false,
  });
}
