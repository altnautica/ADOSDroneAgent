// Remote access: the Tailscale card's state machine and calls, shared by the
// dashboard and the cockpit, plus the Cloudflare tunnel token body.
//
// The card shows one state at a time, derived from `GET
// /api/remote-access/tailscale` (the agent's Tailscale status sidecar).

import { apiFetch, LONG_JOB_TIMEOUT_MS, SLOW_TIMEOUT_MS } from "../api-fetch";
import type {
  RemoteAccessSummary,
  TailscaleConnectResult,
  TailscaleStatus,
} from "../agent-api.generated";

export const TAILSCALE_PATH = "/api/remote-access/tailscale";
export const TAILSCALE_ADMIN_DNS_URL = "https://login.tailscale.com/admin/dns";
export const TAILSCALE_ADMIN_MACHINES_URL = "https://login.tailscale.com/admin/machines";
/** The command the one-click install runs, shown when it fails. */
export const TAILSCALE_INSTALL_COMMAND = "curl -fsSL https://tailscale.com/install.sh | sh";
/** How often the card re-reads the status. */
export const TAILSCALE_POLL_MS = 5_000;

export type TailscaleCardState =
  | { kind: "absent" }
  | { kind: "installing"; logTail: string[] }
  | { kind: "install_failed"; logTail: string[] }
  | { kind: "disconnected" }
  | { kind: "waiting_approval" }
  | { kind: "https_off" }
  | { kind: "ready" }
  | { kind: "published"; url: string };

/** The one state the Tailscale card shows for a status read. */
export function tailscaleCardState(s: TailscaleStatus): TailscaleCardState {
  const job = s.install_job;
  if (job?.state === "running") return { kind: "installing", logTail: job.log_tail };
  if (!s.installed) {
    return job?.state === "failed" ? { kind: "install_failed", logTail: job.log_tail } : { kind: "absent" };
  }
  if (s.backend_state === "NeedsMachineAuth") return { kind: "waiting_approval" };
  if (s.backend_state !== "Running") return { kind: "disconnected" };
  if (!s.https_available) return { kind: "https_off" };
  const url = publishedUrl(s);
  return url ? { kind: "published", url } : { kind: "ready" };
}

/** The HTTPS address the node is published at, or null while not published. */
export function publishedUrl(s: TailscaleStatus): string | null {
  if (!s.serve.enabled) return null;
  if (s.serve.url) return s.serve.url;
  return s.dns_name ? `https://${s.dns_name}` : null;
}

const TAILNET_V4 = /^100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}$/;

/** Whether this page was opened over the node's tailnet (a `.ts.net` name or
 *  a 100.64.0.0/10 address), so stopping Tailscale cuts this very session. */
export function viaTailnet(hostname: string): boolean {
  const h = hostname.toLowerCase().replace(/\.$/, "");
  return h.endsWith(".ts.net") || TAILNET_V4.test(h) || h.replace(/^\[|\]$/g, "").startsWith("fd7a:115c:a1e0:");
}

/** The admin URL a 412 `https_not_enabled_in_tailnet` answer carries. */
export function httpsAdminUrl(body: unknown): string {
  if (body && typeof body === "object" && "admin_url" in body && typeof body.admin_url === "string") {
    return body.admin_url;
  }
  return TAILSCALE_ADMIN_DNS_URL;
}

export function fetchTailscale(signal?: AbortSignal): Promise<TailscaleStatus> {
  return apiFetch<TailscaleStatus>(TAILSCALE_PATH, { signal });
}

export function installTailscale(): Promise<TailscaleStatus> {
  return apiFetch<TailscaleStatus>(`${TAILSCALE_PATH}/install`, { method: "POST", timeoutMs: LONG_JOB_TIMEOUT_MS });
}

/** Connect to the tailnet. Resolves with a login link to approve, or a null
 *  link when the node joined straight away (auth key, or already known). */
export function connectTailscale(authKey?: string): Promise<TailscaleConnectResult> {
  const key = authKey?.trim();
  return apiFetch<TailscaleConnectResult>(`${TAILSCALE_PATH}/connect`, {
    method: "POST",
    timeoutMs: SLOW_TIMEOUT_MS,
    body: key ? { auth_key: key } : {},
  });
}

export function setTailscaleHttps(enabled: boolean): Promise<TailscaleStatus> {
  return apiFetch<TailscaleStatus>(`${TAILSCALE_PATH}/https`, { method: "POST", timeoutMs: SLOW_TIMEOUT_MS, body: { enabled } });
}

export function logoutTailscale(): Promise<TailscaleStatus> {
  return apiFetch<TailscaleStatus>(`${TAILSCALE_PATH}/logout`, { method: "POST", timeoutMs: SLOW_TIMEOUT_MS });
}

export type RemoteSummaryView =
  | { kind: "tailscale"; state: RemoteAccessSummary["tailscale"]["state"]; url: string | null }
  | { kind: "cloudflare" }
  | { kind: "off" };

/** The one-line remote-access state from `/api/status.remote_access`:
 *  Tailscale wins when installed, then a Cloudflare tunnel, else off. */
export function remoteSummaryView(r: RemoteAccessSummary | null | undefined): RemoteSummaryView | null {
  if (!r) return null;
  if (r.tailscale.state !== "absent") return { kind: "tailscale", state: r.tailscale.state, url: r.tailscale.url };
  if (r.cloudflare.enabled) return { kind: "cloudflare" };
  return { kind: "off" };
}

/** The tunnel token body, or null when nothing was entered. */
export function tunnelTokenBody(token: string): { token_or_script: string } | null {
  const trimmed = token.trim();
  return trimmed === "" ? null : { token_or_script: trimmed };
}
