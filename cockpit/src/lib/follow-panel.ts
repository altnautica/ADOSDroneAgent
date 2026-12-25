// The range panel's content (13-hud-v2 §8.1) from the latest `follow.state`:
// the big range and phase word, the recovery line while the subject is sought
// (seconds left of the search budget, the vantage state, what hides the
// subject), the ±2σ interval bar, the geometry line, and the range cues with
// the pipeline latency and the re-acquire mode. Height above ground is the
// bottom row's alone: one AGL on screen, while the follow height lowered under
// leaves and the overhead clearance the pilot reports ahead get a line each.
// Every value reads `—` once the report is older than 2 s, and the phase word
// then reads STALE. Pure, so the panel is a thin view.

import {
  bearing3,
  followSourceLine,
  intervalBar,
  LATENCY_WARN_MS,
  PHASE_TONE,
  RANGE_CUE_ORDER,
  type IntervalBar,
  type PhaseTone,
} from "@ados/web-shared/hud/follow-chrome.ts";
import { followHeightLine, overheadAheadLine, type FollowHeightLine } from "@ados/web-shared/hud/follow-height.ts";
import { followHoldText } from "@ados/web-shared/hud/follow-words.ts";
import { isRecoveryPhase, type FollowState } from "@ados/web-shared/hud/nav-types.ts";
import type { OverheadAhead } from "@ados/web-shared/hud/pilot-fields.ts";
import { FOLLOW_FRESH_MS, formatRange, rangeInterval } from "@ados/web-shared/hud/target-state.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";

const DASH = "—";

export interface FollowPanelModel {
  stale: boolean;
  range: string;
  /** `±0.6` (2σ, one decimal), or null with no sigma. */
  plusMinus: string | null;
  phase: string;
  phaseTone: PhaseTone | "warn";
  bar: IntervalBar | null;
  interval: string | null;
  geometry: string;
  cues: { label: string; lit: boolean }[];
  latency: string;
  latencyWarn: boolean;
  /** The reacquire mode's word (`follow.mode.*`), or null. */
  mode: string | null;
  /** `18 s · On the way · Behind a trunk or column` while recovering, else null. */
  recovery: string | null;
  /** Why the follow holds, in the spec's words (the pilot's own reason when
   *  it refused), else null. */
  hold: string | null;
  /** `Flying under leaves: 3.9 m` and why, while the follow height is lowered. */
  height: FollowHeightLine | null;
  /** `Overhead clearance ahead: 3.9 m in 3 m`, while the pilot reports one. */
  overhead: string | null;
  /** `Following on phone position` or `Predicted` while the follow flies on
   *  that subject source, else null. */
  source: string | null;
}

/** `overhead` is the fresh pilot frame's `overhead_ahead` (null when the
 *  pilot frame is stale or reports none). */
export function followPanelModel(f: FollowState | null, ageMs: number, overhead: OverheadAhead | null = null): FollowPanelModel {
  const stale = f === null || ageMs > FOLLOW_FRESH_MS;
  const v = stale ? null : f;
  const rangeM = v?.rangeM ?? null;
  const sigma = v?.rangeSigmaM ?? null;
  const lit = new Set(v?.rangeCues.map((c) => c.kind) ?? []);
  const dep = (s: string) => specText("follow.geo.depression", { v: s });
  const brg = (s: string) => specText("follow.geo.bearing", { v: s });
  const geo = v
    ? [
        dep(v.depressionDeg !== null ? `${Math.round(v.depressionDeg)}°` : DASH),
        brg(v.bearingDeg !== null ? `${bearing3(v.bearingDeg)}°` : DASH),
        v.targetSpeedMps !== null ? `${v.targetSpeedMps.toFixed(1)} m/s` : `${DASH} m/s`,
      ].join(" · ")
    : `${dep(DASH)} · ${brg(DASH)} · ${DASH} m/s`;
  return {
    stale,
    range: rangeM !== null ? formatRange(rangeM) : `${DASH} m`,
    plusMinus: rangeM !== null && sigma !== null ? `±${(2 * sigma).toFixed(1)}` : null,
    phase: specText(`follow.phase.${v ? v.phase : "stale"}`),
    phaseTone: v ? PHASE_TONE[v.phase] : "warn",
    bar: rangeM !== null ? intervalBar(rangeM, sigma) : null,
    interval: rangeM !== null && sigma !== null ? rangeInterval(rangeM, sigma) : null,
    geometry: geo,
    cues: RANGE_CUE_ORDER.map((k) => ({ label: specText(`follow.cue.${k}`), lit: lit.has(k) })),
    latency: specText("follow.latency", { v: v?.pipelineLatencyMs != null ? `${Math.round(v.pipelineLatencyMs)} ms` : DASH }),
    latencyWarn: (v?.pipelineLatencyMs ?? 0) > LATENCY_WARN_MS,
    mode: v?.reacquireMode === "smart" || v?.reacquireMode === "strict" ? specText(`follow.mode.${v.reacquireMode}`) : null,
    recovery: v && isRecoveryPhase(v.phase) ? recoveryLine(v) : null,
    hold: followHoldText(v),
    height: followHeightLine(v),
    overhead: overheadAheadLine(overhead),
    source: followSourceLine(v?.subjectSource),
  };
}

function recoveryLine(v: FollowState): string | null {
  const parts = [
    v.reacquireRemainingS !== null ? `${Math.max(0, Math.ceil(v.reacquireRemainingS))} s` : null,
    v.vantageState ? specText(`follow.vantage.${v.vantageState}`) : null,
    v.occluder ? specText(`follow.occluder.${v.occluder.kind}`) : null,
  ].filter((p): p is string => p !== null);
  return parts.length > 0 ? parts.join(" · ") : null;
}

/** The compact single line: `10.2 m ±0.6`. */
export function compactFollowLine(m: FollowPanelModel): string {
  return m.plusMinus ? `${m.range} ${m.plusMinus}` : m.range;
}
