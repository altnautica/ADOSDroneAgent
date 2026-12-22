// Scoped MCP tokens: the minted list, minting one (its secret is in the
// answer and nowhere else) and revoking one or all.

import type { McpMintedToken, McpStatus, McpTokenStatus } from "../agent-api.generated";
import { apiFetch } from "../api-fetch";

/** The rights a token can be given here. */
export const MCP_SCOPES = ["read", "safe_write", "admin"] as const;
export type McpScope = (typeof MCP_SCOPES)[number];

/** How long a new token may live, in days. */
export const MCP_TTL_DAYS = [1, 7, 30, 90, 365] as const;
export const DEFAULT_MCP_TTL_DAYS = 30;

const DAY_MS = 24 * 60 * 60 * 1000;

export type McpTokenState = "active" | "expired" | "revoked";

export function mcpTokenState(token: Pick<McpTokenStatus, "expired" | "revoked">): McpTokenState {
  if (token.revoked) return "revoked";
  return token.expired ? "expired" : "active";
}

export function getMcpStatus(signal?: AbortSignal): Promise<McpStatus> {
  return apiFetch<McpStatus>("/api/mcp/status", { signal });
}

export function mintMcpToken(label: string, scopes: readonly McpScope[], days: number): Promise<McpMintedToken> {
  return apiFetch<McpMintedToken>("/api/mcp/tokens", { method: "POST", body: { label, scopes, ttl_ms: days * DAY_MS } });
}

/** Revoke one token, or all of them when `tokenId` is null. */
export function revokeMcpToken(tokenId: string | null): Promise<unknown> {
  return apiFetch("/api/mcp/revoke", { method: "POST", body: tokenId === null ? { all: true } : { token_id: tokenId } });
}
