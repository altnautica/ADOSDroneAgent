// The agent's own services: the inventory (`GET /api/services`) and a restart
// (`POST /api/services/{name}/restart`).

import { apiFetch, SLOW_TIMEOUT_MS } from "../api-fetch";

export interface ServiceEntry {
  name: string;
  active?: boolean;
  state?: string;
  sub_state?: string;
  pid?: number | null;
  memory_mb?: number | null;
  cpu_percent?: number | null;
}

export interface ServiceInventory {
  services: ServiceEntry[];
  /** False when the agent could not query systemd; the list is then unknown,
   *  not empty. */
  systemdAvailable: boolean;
}

/** Read `GET /api/services`. Older agents answer a bare list; current ones an
 *  object with `services` and `systemd_available`. Entries without a name are
 *  dropped rather than drawn as blank rows. */
export function parseServices(body: unknown): ServiceInventory {
  let raw: unknown[] = [];
  let systemdAvailable = true;
  if (Array.isArray(body)) {
    raw = body;
  } else if (body && typeof body === "object") {
    if ("services" in body && Array.isArray(body.services)) raw = body.services;
    if ("systemd_available" in body && body.systemd_available === false) systemdAvailable = false;
  }
  const services: ServiceEntry[] = [];
  for (const s of raw) {
    if (s && typeof s === "object" && "name" in s && typeof s.name === "string" && s.name !== "") {
      services.push({ ...s, name: s.name });
    }
  }
  return { services, systemdAvailable };
}

export async function getServices(signal?: AbortSignal): Promise<ServiceInventory> {
  return parseServices(await apiFetch<unknown>("/api/services", { signal }));
}

export type RestartVerdict = { ok: true; message: string | null } | { ok: false; message: string | null };

/** The restart route answers HTTP 200 for every outcome and carries the
 *  verdict in `status`: only `"ok"` is a restart; an unknown unit, a systemctl
 *  failure, a timeout and an unconfirmed restart are all refusals. */
export function restartVerdict(body: unknown): RestartVerdict {
  if (!body || typeof body !== "object") return { ok: false, message: null };
  const message = "message" in body && typeof body.message === "string" && body.message ? body.message : null;
  return "status" in body && body.status === "ok" ? { ok: true, message } : { ok: false, message };
}

/** Restart one service. Throws when the agent refuses the request (an armed
 *  vehicle among the reasons). */
export async function restartService(name: string): Promise<RestartVerdict> {
  return restartVerdict(
    await apiFetch<unknown>(`/api/services/${encodeURIComponent(name)}/restart`, { method: "POST", timeoutMs: SLOW_TIMEOUT_MS, body: {} }),
  );
}
