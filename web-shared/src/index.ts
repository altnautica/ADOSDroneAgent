// Canonical web code shared by the agent's dashboard and HDMI cockpit: the
// @ados/web-shared npm workspace package, which both apps import as source
// (`@ados/web-shared/<path>`).

export { consumeUrlKey, getApiKey, invalidateApiKeyCache, setApiKey } from "./api-key";
export { clearSession, getSession, onSessionChange, setSession } from "./session";
export {
  ApiError,
  apiFetch,
  credentialHeaders,
  errorDetail,
  isAuthChallenge,
  setAuthChallengeHandler,
  type FetchOptions,
} from "./api-fetch";
export { withMediaAuth } from "./media-auth";
export { WS_TICKET_PROTOCOL, ticketProtocols } from "./ws-ticket";
export { mintWsTicket } from "./ws-ticket-mint";
export { resolveWhepResource, whepUrlFor } from "./whep";
export { startWhep, type WhepResult, type WhepSession } from "./whep-session";
export { HLS_MAX_FATAL_NETWORK_ERRORS, startHls, type HlsResult, type HlsSession } from "./hls";
export {
  VIDEO_NO_FRAME_MS,
  createVideoTransport,
  type TransportKind,
  type VideoFeedState,
  type VideoTransport,
  type VideoTransportOptions,
  type VideoTransportSnapshot,
} from "./video-transport";
export { agentVideoParts } from "./agent-video";
export { useVideoTransport, type UseVideoTransportOptions } from "./use-video-transport";
export {
  inboundVideoCounters,
  readInboundVideo,
  videoStatsBetween,
  type InboundVideoCounters,
  type VideoStats,
  type VideoStatsSample,
} from "./video-stats";
export {
  TIER_LEASE_S,
  TIER_RELEASE_GRACE_MS,
  TIER_RENEW_MS,
  bindMainTierHold,
  createMainTierHold,
  useMainTierHold,
  type MainTierHold,
} from "./main-tier-hold";
export {
  PROFILE_RETRY_MS,
  invalidateProfile,
  normalizeProfile,
  probePairingInfo,
  probeProfile,
  useProfile,
  type AgentProfile,
  type PairingInfoLite,
} from "./use-profile";
export { useWakeLock, type WakeLockState } from "./wake-lock";
export {
  configureResource,
  useResource,
  type Resource,
  type ResourceHooks,
  type ResourceOptions,
} from "./use-resource";
export { ErrorBoundary } from "./error-boundary";
export * from "./format";
export { EXTENSION_THEMES, type ExtensionThemeId } from "./extension-theme.generated";
