import { makeLeaseOwner } from "@ados/web-shared/lease-owner.ts";

/** This cockpit window's vision lease owner, fixed for the page's lifetime. */
export const LEASE_OWNER: string = makeLeaseOwner("cockpit");
