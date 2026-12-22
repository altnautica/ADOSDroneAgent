// Which cards Home shows for a node, row by row. Every row's spans add up to
// the twelve columns: a card the node does not have is left out and its
// neighbours take its room, so a row never ends in a hole.

import type { GroundRole, Profile } from "@ados/web-shared/api/types.ts";

export type HomeCardId =
  | "video"
  | "fc"
  | "radioTx"
  | "radioRx"
  | "mesh"
  | "sources"
  | "capture"
  | "sensors"
  | "jobs"
  | "computeNode"
  | "hardware"
  | "network"
  | "remote"
  | "services";

/** One cell of a row: its cards stacked, and the columns it takes. */
export interface HomeCell {
  cards: readonly HomeCardId[];
  span: number;
}

export const HOME_COLUMNS = 12;

/** Drop the cells with no card and widen the rest, in proportion, to fill
 *  the row. */
export function fitRow(cells: readonly HomeCell[]): HomeCell[] {
  const shown = cells.filter((c) => c.cards.length > 0);
  const total = shown.reduce((sum, c) => sum + c.span, 0);
  let used = 0;
  let placed = 0;
  return shown.map((c) => {
    used += c.span;
    const end = Math.round((used * HOME_COLUMNS) / total);
    const span = end - placed;
    placed = end;
    return { cards: c.cards, span };
  });
}

export function homeRows(profile: Profile, role: GroundRole): HomeCell[][] {
  const lead: Partial<Record<Profile, HomeCell[]>> = {
    drone: [
      { cards: ["video"], span: 7 },
      { cards: ["fc", "radioTx"], span: 5 },
    ],
    ground_station: [
      { cards: ["video"], span: 7 },
      {
        cards: ["radioRx", ...(role === "direct" ? [] : (["mesh"] as const)), ...(role === "receiver" ? (["sources"] as const) : [])],
        span: 5,
      },
    ],
    visor: [
      { cards: ["video"], span: 6 },
      { cards: ["capture", "sensors"], span: 6 },
    ],
    workstation: [
      { cards: ["jobs"], span: 7 },
      { cards: ["computeNode"], span: 5 },
    ],
    compute: [
      { cards: ["jobs"], span: 7 },
      { cards: ["computeNode"], span: 5 },
    ],
  };
  const rows: HomeCell[][] = [
    lead[profile] ?? [],
    [
      { cards: ["hardware"], span: 4 },
      { cards: ["network"], span: 4 },
      { cards: ["remote"], span: 4 },
    ],
    [{ cards: ["services"], span: HOME_COLUMNS }],
  ];
  return rows.map(fitRow).filter((r) => r.length > 0);
}
