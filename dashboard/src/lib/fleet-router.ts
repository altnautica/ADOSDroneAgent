import { queryOptions } from "@tanstack/react-query";

import { getFleetRouter } from "@ados/web-shared/api/fleet-router.ts";

export const fleetRouterQuery = queryOptions({
  queryKey: ["fleet-router"],
  queryFn: ({ signal }) => getFleetRouter(signal),
  refetchInterval: 5_000,
});
