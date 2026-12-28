// What the radio pair state can say about the bound drone. "Bound" is the key
// state (this node holds a pair key), never a claim that the RF link is up.

/** One fleet slot row from `GET /api/wfb/pair` `slots[]`. */
export interface PairSlotWire {
  slot?: number;
  device_id?: string | null;
  /** The drone on the station's own screens. */
  shown?: boolean;
}

export interface PairPeerWire {
  paired_with_device_id?: string | null;
  slots?: PairSlotWire[] | null;
}

/** `GET /api/wfb/pair`. */
export interface WfbPair extends PairPeerWire {
  paired?: boolean;
  /** A ground station whose radio is ready on its own key, with no drone yet. */
  awaiting_drone?: boolean;
  /** ISO stamp. */
  paired_at?: string | null;
  fingerprint?: string | null;
  auto_pair_enabled?: boolean;
  role?: string | null;
}

/** The bound drone's device id: the config peer, else the fleet slot this
 *  station's screens show, else the lowest slot. Null when none names it. */
export function boundPeerId(pair: PairPeerWire | null | undefined): string | null {
  if (pair?.paired_with_device_id) return pair.paired_with_device_id;
  const slots = (pair?.slots ?? []).filter((s) => typeof s.device_id === "string" && s.device_id.length > 0);
  const shown = slots.find((s) => s.shown);
  if (shown?.device_id) return shown.device_id;
  const lowest = [...slots].sort((a, b) => (a.slot ?? 0) - (b.slot ?? 0))[0];
  return lowest?.device_id ?? null;
}

/** A fingerprint shortened for a glance: the first four characters and an
 *  ellipsis ("68e0…"). */
export function shortFingerprint(fp: string | null | undefined): string | null {
  if (!fp) return null;
  return fp.length > 4 ? `${fp.slice(0, 4)}…` : fp;
}
