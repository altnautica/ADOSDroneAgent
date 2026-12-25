// The browser's side of the video policy (`video-transport.ts`), shared like it
// (byte copy in Mission Control, sibling imports only): a dialer over the
// surface's own WHEP and HLS sessions, frame progress on a `<video>`, and the
// off-screen element for a background retry.

import { jitterTunedReader } from "./jitter";
import type { DialResult, FrameWatcher, TransportDialer } from "./video-transport";
import type { WhepResult } from "./whep-session";

/** The part of a peer connection `watchPeerFailure` reads. */
export interface PeerStateSource {
  readonly connectionState: string;
  readonly iceConnectionState: string;
  addEventListener: (type: "connectionstatechange" | "iceconnectionstatechange", cb: () => void) => void;
}

/** Calls `onLost` once, when ICE or the peer connection reports `failed`
 *  (`disconnected` is transient and recovers on its own). */
export function watchPeerFailure(pc: PeerStateSource, onLost: () => void): void {
  let lost = false;
  const check = () => {
    if (lost || (pc.connectionState !== "failed" && pc.iceConnectionState !== "failed")) return;
    lost = true;
    onLost();
  };
  pc.addEventListener("connectionstatechange", check);
  pc.addEventListener("iceconnectionstatechange", check);
}

/** How a surface opens each transport: its credentials and its HLS player. */
export interface TransportLegs {
  whep: (url: string, video: HTMLVideoElement) => Promise<WhepResult>;
  hls?: (url: string, video: HTMLVideoElement, onLost: () => void) => Promise<DialResult>;
}

/** The dialer over `legs`: a WHEP session reports a failed ICE or peer
 *  connection as lost and exposes its receiver counters, each reading also
 *  retuning the jitter buffer (`jitter.ts`); an HLS session reports its own
 *  player giving up. */
export function transportDialer(legs: TransportLegs): TransportDialer {
  return async (kind, url, video, onLost) => {
    if (kind === "hls") return legs.hls?.(url, video, onLost) ?? { ok: false, error: "No HLS player." };
    const res = await legs.whep(url, video);
    if (!res.session) return { ok: false, error: res.error };
    const { pc, close } = res.session;
    watchPeerFailure(pc, onLost);
    return { ok: res.ok, session: { close, inboundVideo: jitterTunedReader(pc) } };
  };
}

type FrameCallbackVideo = HTMLVideoElement & {
  requestVideoFrameCallback?: (cb: (now: number, meta?: { presentedFrames?: number }) => void) => number;
  cancelVideoFrameCallback?: (handle: number) => void;
};

/** Frame progress from `requestVideoFrameCallback`, which also runs for an
 *  element that is hidden, transparent or off-screen, else `timeupdate`. */
export const watchPresentedFrames: FrameWatcher = (video, onFrame) => {
  const v = video as FrameCallbackVideo;
  if (typeof v.requestVideoFrameCallback === "function") {
    let handle = 0;
    let stopped = false;
    const loop = (_now: number, meta?: { presentedFrames?: number }) => {
      if (stopped) return;
      onFrame(meta?.presentedFrames);
      handle = v.requestVideoFrameCallback!(loop);
    };
    handle = v.requestVideoFrameCallback(loop);
    return () => {
      stopped = true;
      v.cancelVideoFrameCallback?.(handle);
    };
  }
  let last = -1;
  const onTime = () => {
    if (video.currentTime !== last) {
      last = video.currentTime;
      onFrame();
    }
  };
  video.addEventListener("timeupdate", onTime);
  video.addEventListener("loadeddata", onTime);
  return () => {
    video.removeEventListener("timeupdate", onTime);
    video.removeEventListener("loadeddata", onTime);
  };
};

/** A muted off-screen element that plays on its own; null with no document. */
export function offscreenVideo(): HTMLVideoElement | null {
  if (typeof document === "undefined") return null;
  const el = document.createElement("video");
  el.muted = true;
  el.playsInline = true;
  el.autoplay = true;
  return el;
}
