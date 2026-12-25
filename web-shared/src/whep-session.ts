// A minimal WHEP player session (byte copy in Mission Control, gated by the
// master scripts/check-cockpit-spec.sh; sibling imports only): one recvonly
// video transceiver (the stream carries no audio; offering an audio transceiver
// negotiates an m= section that never delivers bytes), the exchange from the
// shared `./whep`, and a close that DELETEs the session resource. The surface
// passes the credentials it holds.

import { withDeadline } from "./deadline";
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

export interface WhepSessionOptions {
  /** The front's credential headers, read for the offer and again for the
   *  DELETE, so a session renewed in between still ends it. */
  credentials?: () => Record<string, string>;
  /** The URL the offer is POSTed to when it differs from the endpoint. */
  offerUrl?: string;
  signal?: AbortSignal;
}

const ICE_GATHER_MS = 1500;
/** The deadline for the server's answer to one offer. */
export const WHEP_OFFER_TIMEOUT_MS = 8000;

export async function startWhep(
  whepUrl: string,
  videoEl: HTMLVideoElement,
  { credentials = () => ({}), offerUrl, signal: outer }: WhepSessionOptions = {},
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
    const deleted = resourceUrl ? deleteWhepResource(resourceUrl, credentials()) : null;
    // The picture goes at once, never after the server's answer. A recvonly
    // connection has no senders; stop the receiver tracks and the copies handed
    // to the element's stream so no track outlives the session.
    pc.getReceivers().forEach((r) => r.track?.stop());
    stream.getTracks().forEach((t) => {
      t.stop();
      stream.removeTrack(t);
    });
    pc.close();
    if (videoEl.srcObject === stream) videoEl.srcObject = null;
    await deleted;
  };

  try {
    await pc.setLocalDescription(await pc.createOffer());
    await waitForIceGathering(pc, ICE_GATHER_MS);
    const localDesc = pc.localDescription;
    if (!localDesc) throw new Error("Failed to build SDP offer.");

    const answer = await withDeadline(WHEP_OFFER_TIMEOUT_MS, outer, (signal) =>
      postWhepOffer(whepUrl, localDesc.sdp, { headers: credentials(), offerUrl, signal }),
    );
    resourceUrl = answer.resourceUrl;

    await pc.setRemoteDescription({ type: "answer", sdp: answer.answerSdp });
    return { ok: true, session: { pc, resourceUrl, close } };
  } catch (err) {
    await close();
    return { ok: false, error: err instanceof Error ? err.message : String(err) };
  }
}
