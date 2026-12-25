import { useQuery } from "@tanstack/react-query";

import type { CatalogResponse } from "@ados/web-shared/plugin-catalog.ts";
import { apiFetch, SLOW_TIMEOUT_MS } from "@ados/web-shared/api-fetch.ts";

/** The bundled extension catalog. It is compiled into the agent, so it cannot
 *  change while the page is open: fetch once, never poll. */
export function usePluginCatalog() {
  return useQuery<CatalogResponse>({
    queryKey: ["plugin-catalog"],
    queryFn: ({ signal }) => apiFetch<CatalogResponse>("/api/v1/plugins/catalog", { signal, timeoutMs: SLOW_TIMEOUT_MS }),
    staleTime: Infinity,
  });
}
