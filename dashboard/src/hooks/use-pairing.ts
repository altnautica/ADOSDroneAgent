import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { apiFetch, SLOW_TIMEOUT_MS } from "@ados/web-shared/api-fetch.ts";

/** `GET /api/pairing/info`. A node has one owner: `owner_id`/`paired_at` are
 *  set only while paired. */
export interface PairingInfo {
  device_id: string;
  name?: string;
  paired: boolean;
  owner_id: string | null;
  /** Unix seconds. */
  paired_at: number | null;
  /** Resolved node profile (`drone`, `ground_station`, `workstation`, ...). */
  profile?: string | null;
  /** Ground-station mesh role; null on every other profile. */
  role?: string | null;
  mdns_host?: string | null;
}

export const PAIRING_POLL_MS = 5_000;

export function usePairingInfo() {
  return useQuery<PairingInfo>({
    queryKey: ["pairing-info"],
    queryFn: ({ signal }) => apiFetch<PairingInfo>("/api/pairing/info", { signal }),
    refetchInterval: PAIRING_POLL_MS,
  });
}

export function useUnpair() {
  const qc = useQueryClient();
  return useMutation({
    // Unpairing cuts Mission Control off the vehicle: the agent refuses it
    // while armed unless forced (`withArmedRetry`).
    mutationFn: (force: boolean = false) =>
      apiFetch(force ? "/api/pairing/unpair?force=1" : "/api/pairing/unpair", { method: "POST", timeoutMs: SLOW_TIMEOUT_MS }),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["pairing-info"] }),
  });
}

/** One phone receiver waiting for approval on a ground station
 *  (`GET /api/v1/ground-station/wfb/invite`). */
export interface PhoneInvite {
  invite_id: string;
  label: string;
  /** SHA-256 prefix of the phone's key, also shown on the phone. */
  phone_fingerprint: string;
  expires_at_ms: number;
}

export function usePhoneInvites() {
  return useQuery<{ pending: PhoneInvite[] }>({
    queryKey: ["phone-invites"],
    queryFn: ({ signal }) =>
      apiFetch<{ pending: PhoneInvite[] }>("/api/v1/ground-station/wfb/invite", { signal }),
    refetchInterval: 2_000,
  });
}

export function useDecidePhoneInvite() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: ({ id, decision }: { id: string; decision: "approve" | "reject" }) =>
      apiFetch(`/api/v1/ground-station/wfb/invite/${encodeURIComponent(id)}/${decision}`, {
        method: "POST",
        timeoutMs: SLOW_TIMEOUT_MS,
      }),
    onSettled: () => qc.invalidateQueries({ queryKey: ["phone-invites"] }),
  });
}
