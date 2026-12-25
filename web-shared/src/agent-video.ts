// The video policy's parts for a page the agent serves itself: the page's own
// credentials on both transports, hls.js behind HLS, and the words from the
// page's locale.

import { credentialHeaders } from "./api-fetch";
import { startHls } from "./hls";
import i18n from "./i18n";
import { withMediaAuth } from "./media-auth";
import type { VideoTransportOptions } from "./video-transport";
import { offscreenVideo, transportDialer, watchPresentedFrames } from "./video-transport-browser";
import { startWhep } from "./whep-session";

export const agentVideoParts: Pick<VideoTransportOptions, "dial" | "watchFrames" | "createProbe" | "errorText"> = {
  dial: transportDialer({
    // Header first; the URL copy survives proxies and redirects that drop it.
    whep: (url, video) => startWhep(url, video, { credentials: credentialHeaders, offerUrl: withMediaAuth(url) }),
    hls: startHls,
  }),
  watchFrames: watchPresentedFrames,
  createProbe: offscreenVideo,
  errorText: (error) => i18n.t(`video.error.${error}`),
};
