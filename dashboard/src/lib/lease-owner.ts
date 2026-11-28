import { makeLeaseOwner } from "@ados/web-shared/lease-owner.ts";

/** This dashboard tab's vision lease owner, fixed for the page's lifetime, so
 *  two dashboard tabs never drop each other's lease. */
export const LEASE_OWNER: string = makeLeaseOwner("dashboard");
