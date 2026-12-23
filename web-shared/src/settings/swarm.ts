// The Swarm settings page model: the built-in formation generators the config
// model accepts (a name outside this set is refused), and the field bounds.

export const FORMATIONS = ["line", "column", "wedge", "grid", "circle"] as const;
export type Formation = (typeof FORMATIONS)[number];

export const FORMATION_LABEL = {
  line: { labelKey: "settingsMore.swarm.formationLine", descriptionKey: "settingsMore.swarm.formationLineDesc" },
  column: { labelKey: "settingsMore.swarm.formationColumn", descriptionKey: "settingsMore.swarm.formationColumnDesc" },
  wedge: { labelKey: "settingsMore.swarm.formationWedge", descriptionKey: "settingsMore.swarm.formationWedgeDesc" },
  grid: { labelKey: "settingsMore.swarm.formationGrid", descriptionKey: "settingsMore.swarm.formationGridDesc" },
  circle: { labelKey: "settingsMore.swarm.formationCircle", descriptionKey: "settingsMore.swarm.formationCircleDesc" },
} as const satisfies Record<Formation, { labelKey: string; descriptionKey: string }>;

export const SWARM_KEYS = {
  enabled: "swarm.enabled",
  mode: "swarm.mode",
  formation: "swarm.default_formation",
  spacing: "swarm.default_spacing",
} as const;

/** The swarm modes the config model accepts (`swarm.mode`). */
export type SwarmMode = "hold" | "flocking" | "formation";
export const SWARM_MODES: readonly SwarmMode[] = ["hold", "flocking", "formation"];

/** The swarm block's operator fields (`swarm.*` in the agent config). Gains
 *  are integer percentages (40 means 0.40); radii are whole metres. Every
 *  bound comes from the config schema. */
export interface SwarmBlock {
  enabled?: boolean;
  mode?: SwarmMode;
  default_formation?: Formation;
  default_spacing?: number;
  flock?: {
    cohesion?: number;
    alignment?: number;
    separation_gain?: number;
    radius_m?: number;
    neighbors?: number;
  };
  separation?: { radius_m?: number; hard_m?: number };
}

/** The repulsion radius must stay above the hard floor (true while either
 *  value is unread). */
export function separationOrderOk(radiusM: number | undefined, hardM: number | undefined): boolean {
  return radiusM == null || hardM == null || radiusM > hardM;
}

export function toFormation(v: unknown): Formation | null {
  return (FORMATIONS as readonly unknown[]).includes(v) ? (v as Formation) : null;
}

export function toSwarmMode(v: unknown): SwarmMode | null {
  return (SWARM_MODES as readonly unknown[]).includes(v) ? (v as SwarmMode) : null;
}
