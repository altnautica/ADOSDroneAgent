// The one video policy every web surface plays through: the agent's two SPAs,
// and Mission Control's private players (byte copy, gated by the master
// scripts/check-cockpit-spec.sh). It imports only its sibling `./video-stats`:
// the dialer, the frame watcher, the probe element and the words come from the
// surface (`video-transport-browser.ts` holds the browser's side of them).
//
// A transport that negotiated is only a candidate: the feed is `live` once a
// frame has actually been presented, and it is `frozen` once frames stop for
// `noFrameMs`. Frame progress comes from `requestVideoFrameCallback` (with a
// `timeupdate` fallback where it is missing), never from the handshake.
//
// Policy, per failure exactly one step:
//   - dial `order[0]`; a dial failure, a lost session or no first frame moves
//     to the next transport (while recovering, see below, only a lost
//     session does); when the last one fails the state is `failed` and
//     the cascade restarts from the top after `retryMs`, always the same
//     delay and for as long as the feed is wanted;
//   - a feed that presented a frame within the last `recoverWindowMs` is
//     recovering, not absent: a source outage ends with the agent's path
//     coming back, and every dial is a cheap probe of whether it has (one
//     the path cannot serve is refused at once), so the restart comes every
//     `recoverRetryMs`, and a WHEP session that shows no
//     first frame within `recoverFirstFrameMs` (the encoder sends a keyframe
//     at least every second) counts as failed, so frames are back about a
//     second after the path is. A WHEP dial refused or silent while
//     recovering (the encoder respawning for a profile change) restarts from
//     the top rather than moving to HLS;
//   - a freeze (no frame shown for `noFrameMs`) re-dials the current
//     transport, but only once the receiver's byte count has also stopped
//     growing for `noFrameMs`: a picture that holds while bytes still arrive
//     is a decoder waiting for a keyframe (an encoder restarting with a new
//     resolution), which the same session recovers from, so it shows `frozen`
//     and is re-dialled only if it stays frozen for `decodeStallMs`. A freeze
//     never moves down the order: a lost session (ICE or the peer connection
//     `failed`) does, and so does a dial failure or a session that never shows
//     a first frame outside recovery, flagged `highLatency` when that step
//     trades WHEP for HLS;
//   - while playing on a transport ranked below WHEP, WHEP is re-tried every
//     `primaryRetryMs` on an off-screen element and adopted only once it
//     presents a frame, so a viewer whose WHEP never works keeps its picture;
//   - a hidden page presents no frames, so nothing counts as frozen there. A
//     page hidden for `hiddenGraceMs` closes its session, so the node does not
//     stream to a tab nobody sees, and dials again the moment it is shown.

import { videoStatsBetween, type InboundVideoCounters, type VideoStats, type VideoStatsSample } from "./video-stats";

export type TransportKind = "whep" | "hls";
export type VideoFeedState = "connecting" | "live" | "frozen" | "failed";

export interface VideoTransportSnapshot {
  state: VideoFeedState;
  transport: TransportKind | null;
  /** True while playing HLS because WHEP failed. */
  highLatency: boolean;
  error: string | null;
  width: number | null;
  height: number | null;
}

export interface TransportSession {
  close: () => void | Promise<void>;
  /** The receiver's video counters (WHEP); absent for HLS. */
  inboundVideo?: () => Promise<InboundVideoCounters | null>;
}

export interface DialResult {
  ok: boolean;
  session?: TransportSession;
  error?: string;
}

export type TransportDialer = (
  kind: TransportKind,
  url: string,
  video: HTMLVideoElement,
  onLost: () => void,
) => Promise<DialResult>;

/** Calls `onFrame` per presented frame, with the element's running
 *  `presentedFrames` count where the browser reports it. */
export type FrameWatcher = (video: HTMLVideoElement, onFrame: (presentedFrames?: number) => void) => () => void;

/** The failures the policy names itself; a dial names its own. */
export type VideoTransportError = "noFrames" | "sessionLost" | "transportFailed";

const ERROR_TEXT: Record<VideoTransportError, string> = {
  noFrames: "No video frames received.",
  sessionLost: "Video session lost.",
  transportFailed: "Video transport failed.",
};

/** The part of the document the transport reads: whether the page is shown. */
export interface PageVisibility {
  readonly visibilityState: DocumentVisibilityState;
  addEventListener: (type: "visibilitychange", cb: () => void) => void;
  removeEventListener: (type: "visibilitychange", cb: () => void) => void;
}

export interface VideoTransportOptions {
  order: TransportKind[];
  whepUrl: string;
  hlsUrl: string;
  video: HTMLVideoElement;
  noFrameMs?: number;
  firstFrameMs?: number;
  retryMs?: number;
  /** How long after the last presented frame the feed counts as recovering. */
  recoverWindowMs?: number;
  /** The restart delay while recovering. */
  recoverRetryMs?: number;
  /** The WHEP first-frame wait while recovering. */
  recoverFirstFrameMs?: number;
  /** How long a picture may stay frozen while bytes still arrive before the
   *  session is re-dialled anyway. */
  decodeStallMs?: number;
  primaryRetryMs?: number;
  /** How long a hidden page keeps its session. */
  hiddenGraceMs?: number;
  onChange?: (snapshot: VideoTransportSnapshot) => void;
  /** The receive rates, once a second while a session plays; null on stop. */
  onStats?: (stats: VideoStats | null) => void;
  dial: TransportDialer;
  watchFrames: FrameWatcher;
  /** An off-screen element for the background WHEP retry; without one, or on
   *  null, there is no such retry. */
  createProbe?: () => HTMLVideoElement | null;
  /** The words for a failure (a surface's own locale); English when omitted. */
  errorText?: (error: VideoTransportError) => string;
  /** The page whose visibility gates the session; null: always shown. */
  page?: PageVisibility | null;
}

export interface VideoTransport {
  start: () => void;
  stop: () => void;
  snapshot: () => VideoTransportSnapshot;
}

/** No new frame for this long marks the picture frozen. */
export const VIDEO_NO_FRAME_MS = 3000;
/** A feed that presented a frame this recently is recovering (see the policy). */
export const VIDEO_RECOVER_WINDOW_MS = 60_000;
/** A decoder that shows nothing this long while bytes arrive is stuck. */
export const VIDEO_DECODE_STALL_MS = 7000;
/** The restart delay once every transport has failed. */
export const VIDEO_RETRY_MS = 3000;
/** A page hidden this long closes its session. */
export const VIDEO_HIDDEN_GRACE_MS = 5000;
/** The background WHEP retry while playing a lower-ranked transport. */
export const VIDEO_PRIMARY_RETRY_MS = 10_000;
const STATS_INTERVAL_MS = 1000;

export function createVideoTransport(opts: VideoTransportOptions): VideoTransport {
  const {
    order,
    video,
    noFrameMs = VIDEO_NO_FRAME_MS,
    firstFrameMs = 8000,
    retryMs = VIDEO_RETRY_MS,
    recoverWindowMs = VIDEO_RECOVER_WINDOW_MS,
    recoverRetryMs = 1000,
    recoverFirstFrameMs = 3000,
    decodeStallMs = VIDEO_DECODE_STALL_MS,
    primaryRetryMs = VIDEO_PRIMARY_RETRY_MS,
    hiddenGraceMs = VIDEO_HIDDEN_GRACE_MS,
    onChange,
    onStats,
    dial,
    watchFrames,
    createProbe,
    errorText = (error) => ERROR_TEXT[error],
    page = typeof document === "undefined" ? null : document,
  } = opts;
  const urlFor = (kind: TransportKind) => (kind === "whep" ? opts.whepUrl : opts.hlsUrl);
  const whepRank = order.indexOf("whep");

  let snap: VideoTransportSnapshot = {
    state: "connecting",
    transport: null,
    highLatency: false,
    error: null,
    width: null,
    height: null,
  };
  let running = false;
  let gen = 0;
  let index = 0;
  let session: TransportSession | null = null;
  let stopFrames: (() => void) | null = null;
  let adoptedStream: MediaProvider | null = null;
  let lastFrameAt = 0;
  /** When any session last presented a frame; 0 before the first. */
  let lastLiveAt = 0;
  let sessionStartedAt = 0;
  let sawFrame = false;
  /** Frames presented in this session: the element's own count, else ours. */
  let presentedFrames = 0;
  let prevSample: VideoStatsSample | null = null;
  /** When a sample last saw the receiver's byte count grow; 0 for never. */
  let lastBytesAt = 0;
  let watchdog: ReturnType<typeof setInterval> | null = null;
  let statsTimer: ReturnType<typeof setInterval> | null = null;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;
  let primaryTimer: ReturnType<typeof setTimeout> | null = null;
  let probeGen = 0;
  let hiddenTimer: ReturnType<typeof setTimeout> | null = null;
  /** The page is hidden past the grace, or was from the start: nothing plays. */
  let suspended = false;

  const emit = (patch: Partial<VideoTransportSnapshot>) => {
    const next = { ...snap, ...patch };
    const changed = (Object.keys(next) as (keyof VideoTransportSnapshot)[]).some(
      (k) => next[k] !== snap[k],
    );
    snap = next;
    if (changed) onChange?.(snap);
  };

  const clearTimers = () => {
    clearInterval(watchdog ?? undefined);
    clearInterval(statsTimer ?? undefined);
    clearTimeout(retryTimer ?? undefined);
    clearTimeout(primaryTimer ?? undefined);
    watchdog = statsTimer = retryTimer = primaryTimer = null;
    probeGen += 1;
  };

  const teardown = () => {
    clearTimers();
    stopFrames?.();
    stopFrames = null;
    const s = session;
    session = null;
    if (s) void Promise.resolve(s.close()).catch(() => undefined);
    if (adoptedStream && video.srcObject === adoptedStream) video.srcObject = null;
    adoptedStream = null;
  };

  const isHighLatency = (i: number) => order[i] === "hls" && whepRank !== -1 && whepRank < i;

  const recovering = () => lastLiveAt > 0 && Date.now() - lastLiveAt < recoverWindowMs;

  const onFrame = (presented?: number) => {
    lastFrameAt = Date.now();
    lastLiveAt = lastFrameAt;
    sawFrame = true;
    presentedFrames = typeof presented === "number" ? presented : presentedFrames + 1;
    const w = video.videoWidth > 0 ? video.videoWidth : null;
    const h = video.videoHeight > 0 ? video.videoHeight : null;
    if (snap.state !== "live" || snap.width !== w || snap.height !== h) {
      emit({ state: "live", error: null, width: w, height: h });
    }
  };

  /** One stats sample: the receiver's counters and the frames shown. */
  const sampleStats = async (myGen: number) => {
    let inbound: InboundVideoCounters | null = null;
    try {
      inbound = (await session?.inboundVideo?.()) ?? null;
    } catch {
      inbound = null;
    }
    if (myGen !== gen) return;
    const cur: VideoStatsSample = { at: Date.now(), presentedFrames, inbound };
    if (prevSample) {
      const before = prevSample.inbound?.bytesReceived;
      if (inbound && before !== undefined && inbound.bytesReceived > before) lastBytesAt = cur.at;
      onStats?.(videoStatsBetween(prevSample, cur));
    }
    prevSample = cur;
  };

  const armSession = (myGen: number) => {
    sessionStartedAt = Date.now();
    lastFrameAt = 0;
    sawFrame = false;
    presentedFrames = 0;
    prevSample = null;
    lastBytesAt = 0;
    const firstWait = order[index] === "whep" && recovering() ? Math.min(firstFrameMs, recoverFirstFrameMs) : firstFrameMs;
    stopFrames = watchFrames(video, onFrame);
    const tick = Math.max(100, Math.min(500, Math.floor(noFrameMs / 2)));
    watchdog = setInterval(() => {
      if (myGen !== gen || page?.visibilityState === "hidden") return;
      const now = Date.now();
      if (!sawFrame) {
        if (now - sessionStartedAt >= firstWait) failCurrent(myGen, errorText("noFrames"));
        return;
      }
      const stalledFor = now - lastFrameAt;
      if (stalledFor < noFrameMs) return;
      // Bytes still arriving: the decoder is behind, not the session gone.
      const bytesFlowing = lastBytesAt > 0 && now - lastBytesAt < noFrameMs;
      if (bytesFlowing && stalledFor < decodeStallMs) {
        if (snap.state !== "frozen") emit({ state: "frozen" });
        return;
      }
      onFreeze(myGen);
    }, tick);
    void sampleStats(myGen);
    statsTimer = setInterval(() => void sampleStats(myGen), STATS_INTERVAL_MS);
    schedulePrimaryRetry(myGen);
  };

  /** Dial `order[i]`. A freeze re-dial keeps showing `frozen` until a frame
   *  arrives, so the operator is not told the picture is merely connecting. */
  const dialIndex = async (i: number, state: VideoFeedState = "connecting") => {
    teardown();
    const myGen = ++gen;
    index = i;
    const kind = order[i];
    emit({ state, transport: kind, highLatency: isHighLatency(i) });
    const result = await dial(kind, urlFor(kind), video, () => {
      if (myGen === gen) failCurrent(myGen, errorText("sessionLost"), true);
    });
    if (myGen !== gen || !running) {
      if (result.session) void Promise.resolve(result.session.close()).catch(() => undefined);
      return;
    }
    if (!result.ok || !result.session) {
      failCurrent(myGen, result.error ?? errorText("transportFailed"));
      return;
    }
    session = result.session;
    armSession(myGen);
  };

  /** One step down the order, or `failed` plus a restart from the top. A
   *  recovering WHEP feed steps down only for a lost session: a refused or
   *  silent dial then is the agent's path coming back, not WHEP failing. */
  function failCurrent(myGen: number, error: string, lost = false) {
    if (myGen !== gen || !running) return;
    const holdWhep = !lost && order[index] === "whep" && recovering();
    if (index + 1 < order.length && !holdWhep) {
      void dialIndex(index + 1);
      return;
    }
    teardown();
    gen += 1;
    emit({ state: "failed", error, width: null, height: null });
    retryTimer = setTimeout(
      () => {
        retryTimer = null;
        if (running) void dialIndex(0);
      },
      recovering() ? recoverRetryMs : retryMs,
    );
  }

  /** A freeze re-dials the transport it froze on; it never moves down. */
  function onFreeze(myGen: number) {
    if (myGen !== gen) return;
    emit({ state: "frozen" });
    void dialIndex(index, "frozen");
  }

  function schedulePrimaryRetry(myGen: number) {
    if (whepRank === -1 || whepRank >= index) return;
    const myProbe = ++probeGen;
    primaryTimer = setTimeout(async () => {
      primaryTimer = null;
      const probe = createProbe?.();
      if (!probe || myGen !== gen || myProbe !== probeGen) return;
      const res = await dial("whep", opts.whepUrl, probe, () => undefined);
      if (!res.ok || !res.session || myGen !== gen || myProbe !== probeGen) {
        if (res.session) void Promise.resolve(res.session.close()).catch(() => undefined);
        if (myGen === gen && myProbe === probeGen) schedulePrimaryRetry(myGen);
        return;
      }
      const probeSession = res.session;
      const presented = await new Promise<boolean>((resolve) => {
        const stop = watchFrames(probe, () => {
          clearTimeout(timer);
          stop();
          resolve(true);
        });
        const timer = setTimeout(() => {
          stop();
          resolve(false);
        }, firstFrameMs);
      });
      if (!presented || myGen !== gen || myProbe !== probeGen) {
        void Promise.resolve(probeSession.close()).catch(() => undefined);
        if (myGen === gen && myProbe === probeGen) schedulePrimaryRetry(myGen);
        return;
      }
      // Adopt: the probe proved WHEP presents frames, so swap it in.
      const stream = probe.srcObject;
      probe.srcObject = null;
      teardown();
      const adoptGen = ++gen;
      index = whepRank;
      video.srcObject = stream;
      adoptedStream = stream;
      session = probeSession;
      emit({ state: "connecting", transport: "whep", highLatency: false, error: null });
      armSession(adoptGen);
    }, primaryRetryMs);
  }

  const suspend = () => {
    suspended = true;
    gen += 1;
    teardown();
    onStats?.(null);
    emit({ state: "connecting", error: null, width: null, height: null });
  };

  const onVisibility = () => {
    clearTimeout(hiddenTimer ?? undefined);
    hiddenTimer = null;
    if (page?.visibilityState === "hidden") {
      if (!suspended) hiddenTimer = setTimeout(suspend, hiddenGraceMs);
      return;
    }
    if (suspended) {
      suspended = false;
      void dialIndex(0);
      return;
    }
    // Shown again within the grace: the hidden time counts for no stall.
    sessionStartedAt = lastFrameAt = Date.now();
  };

  return {
    start() {
      if (running) return;
      running = true;
      if (order.length === 0) {
        emit({ state: "failed", transport: null, error: "No video transport configured." });
        return;
      }
      page?.addEventListener("visibilitychange", onVisibility);
      suspended = page?.visibilityState === "hidden";
      if (!suspended) void dialIndex(0);
    },
    stop() {
      running = false;
      page?.removeEventListener("visibilitychange", onVisibility);
      clearTimeout(hiddenTimer ?? undefined);
      hiddenTimer = null;
      gen += 1;
      teardown();
      onStats?.(null);
    },
    snapshot: () => snap,
  };
}
