// Minimal WHEP player for a page the agent serves itself: one recvonly video
// transceiver (the stream carries no audio; offering an audio transceiver
// negotiates an m= section that never delivers bytes), the exchange from the
// shared `./whep`, and a close that DELETEs the session resource.

import { credentialHeaders } from "./api-fetch";
import { withDeadline } from "./deadline";
import { withMediaAuth } from "./media-auth";
import { deleteWhepResource, postWhepOffer, waitForIceGathering } from "./whep";

export interface WhepSession {
  pc: RTCPeerConnection;
  resourceUrl: string | null;
  close: () => Promise<void>;
}

export interface WhepResult {
  ok: boolean;
  session?: WhepSession;
  error?: string;
}

const ICE_GATHER_MS = 1500;
/** The deadline for the server's answer to one offer. */
export const WHEP_OFFER_TIMEOUT_MS = 8000;

export async function startWhep(
  whepUrl: string,
  videoEl: HTMLVideoElement,
  opts: { signal?: AbortSignal } = {},
): Promise<WhepResult> {
  const pc = new RTCPeerConnection({ bundlePolicy: "max-bundle" });
  pc.addTransceiver("video", { direction: "recvonly" });

  const stream = new MediaStream();
  videoEl.srcObject = stream;
  pc.ontrack = (ev) => {
    for (const t of ev.streams[0]?.getTracks() ?? [ev.track]) stream.addTrack(t);
  };

  let resourceUrl: string | null = null;
  let closed = false;

  const close = async () => {
    if (closed) return;
    closed = true;
    if (resourceUrl) await deleteWhepResource(resourceUrl, credentialHeaders());
    // A recvonly connection has no senders; stop the receiver tracks and the
    // copies handed to the element's stream so no track outlives the session.
    pc.getReceivers().forEach((r) => r.track?.stop());
    stream.getTracks().forEach((t) => {
      t.stop();
      stream.removeTrack(t);
    });
    pc.close();
    if (videoEl.srcObject === stream) videoEl.srcObject = null;
  };

  try {
    await pc.setLocalDescription(await pc.createOffer());
    await waitForIceGathering(pc, ICE_GATHER_MS);
    const localDesc = pc.localDescription;
    if (!localDesc) throw new Error("Failed to build SDP offer.");

    // Header first; the URL copy survives proxies and redirects that drop it.
    const answer = await withDeadline(WHEP_OFFER_TIMEOUT_MS, opts.signal, (signal) =>
      postWhepOffer(whepUrl, localDesc.sdp, {
        headers: credentialHeaders(),
        offerUrl: withMediaAuth(whepUrl),
        signal,
      }),
    );
    resourceUrl = answer.resourceUrl;

    await pc.setRemoteDescription({ type: "answer", sdp: answer.answerSdp });
    return { ok: true, session: { pc, resourceUrl, close } };
  } catch (err) {
    await close();
    return { ok: false, error: err instanceof Error ? err.message : String(err) };
  }
}
