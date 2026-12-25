// What the video policy (`video-transport.ts`) uses of the browser: the WHEP
// and HLS dialer, frame progress on a `<video>`, and the off-screen element
// for a background retry. The policy takes each as an option, so its tests run
// without a browser.

import { startHls } from "./hls";
import { jitterTunedReader } from "./jitter";
import type { FrameWatcher, TransportDialer } from "./video-transport";
import { startWhep } from "./whep-session";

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

/** The production dialer: a WHEP session reports a failed ICE or peer
 *  connection as lost and exposes its receiver counters, each reading also
 *  retuning the jitter buffer (`jitter.ts`); an HLS session reports hls.js
 *  giving up. */
export const defaultDialer: TransportDialer = async (kind, url, video, onLost) => {
  if (kind === "hls") return startHls(url, video, onLost);
  const res = await startWhep(url, video);
  if (!res.session) return res;
  const { pc, close } = res.session;
  watchPeerFailure(pc, onLost);
  return { ok: res.ok, session: { close, inboundVideo: jitterTunedReader(pc) } };
};

type FrameCallbackVideo = HTMLVideoElement & {
  requestVideoFrameCallback?: (cb: (now: number, meta?: { presentedFrames?: number }) => void) => number;
  cancelVideoFrameCallback?: (handle: number) => void;
};

/** Frame progress from `requestVideoFrameCallback`, else `timeupdate`. */
export const defaultFrameWatcher: FrameWatcher = (video, onFrame) => {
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
export function defaultProbe(): HTMLVideoElement | null {
  if (typeof document === "undefined") return null;
  const el = document.createElement("video");
  el.muted = true;
  el.playsInline = true;
  el.autoplay = true;
  return el;
}
