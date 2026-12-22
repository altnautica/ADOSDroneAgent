// The node's one-glance status row on the System screen: FC/MAV, hardware,
// video, network, remote access and pairing, built by the pure `buildTiles`
// rules. Every input is a live read or absent, so a dead source claims nothing.

import { Tile, TileGrid } from "@/components/ui/data";
import type { Severity } from "@ados/web-shared/format.ts";
import "@ados/web-shared/i18n.ts";
import { buildTiles, type TileInputs } from "@ados/web-shared/status-tiles.ts";
import type { Tone } from "@ados/web-shared/tone.ts";

const SEVERITY_TONE: Record<Severity, Tone | undefined> = {
  ok: undefined,
  warn: "warn",
  err: "err",
  info: undefined,
  idle: "muted",
};

export function StatusTilesCard(inputs: TileInputs) {
  return (
    <TileGrid>
      {buildTiles(inputs).map((tile) => (
        <Tile
          key={tile.id}
          label={tile.label}
          value={tile.value}
          hint={<span title={tile.title}>{tile.sub}</span>}
          tone={SEVERITY_TONE[tile.severity]}
        />
      ))}
    </TileGrid>
  );
}
