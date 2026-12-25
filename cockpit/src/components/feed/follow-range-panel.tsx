// The range panel (13-hud-v2 §8.1, L2, read-only): bottom-centre over the
// video, above the bottom chrome, shown in following mode. Range and phase,
// the ±2σ interval bar, the target geometry, and the range cues with the
// pipeline latency and the re-acquire mode; height above ground is the bottom
// row's alone. Rows by width class: one merged line at compact, two rows at
// medium, four above; while the subject is sought, the recovery line (seconds
// left, the vantage state, what hides the subject) sits under the range, then
// the follow height lowered under leaves (with why), the overhead clearance
// the pilot reports ahead, and the subject source when the follow flies on
// the phone's position or a prediction, each only while it applies.

import type { WidthClass } from "@/lib/cockpit-layout";
import { compactFollowLine, followPanelModel } from "@/lib/follow-panel";
import { cn } from "@ados/web-shared/ui/cn.ts";
import type { PhaseTone } from "@ados/web-shared/hud/follow-chrome.ts";
import type { FollowState } from "@ados/web-shared/hud/nav-types.ts";
import type { OverheadAhead } from "@ados/web-shared/hud/pilot-fields.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";

const PHASE_CLASS: Record<PhaseTone | "warn", string> = {
  track: "text-hud-track",
  coast: "text-hud-coast",
  warn: "text-hud-warn",
  crit: "text-hud-crit",
  muted: "text-hud-muted",
};

export function FollowRangePanel({
  follow,
  ageMs,
  widthClass,
  overhead = null,
}: {
  follow: FollowState | null;
  ageMs: number;
  widthClass: WidthClass;
  /** The fresh pilot frame's `overhead_ahead`, or null. */
  overhead?: OverheadAhead | null;
}) {
  const m = followPanelModel(follow, ageMs, overhead);
  const plate = cn(
    "pointer-events-none rounded-lg border border-hud-hair bg-hud-glass-strong font-mono backdrop-blur-hud",
    m.stale && "opacity-50",
  );

  if (widthClass === "compact") {
    return (
      <div className={cn(plate, "px-[10px] py-[4px] text-[13px] text-hud-ink")} role="status" aria-label={specText("follow.range")}>
        {compactFollowLine(m)} <span className={PHASE_CLASS[m.phaseTone]}>{m.phase}</span>
        {m.hold ? <span className="text-hud-warn" data-testid="follow-hold"> · {m.hold}</span> : null}
        {m.source ? <span className="text-hud-coast" data-testid="follow-subject-source"> · {m.source}</span> : null}
      </div>
    );
  }

  const full = widthClass === "expanded" || widthClass === "tv";
  const bigPx = widthClass === "tv" ? 34 : 28;
  return (
    <div
      className={cn(plate, "flex flex-col gap-[5px] px-[13px] py-[8px] text-hud-ink")}
      style={{ width: widthClass === "tv" ? 400 : full ? 320 : undefined }}
      role="status"
      aria-label={specText("follow.range")}
    >
      <div className="flex items-baseline justify-between gap-[13px]">
        <span className="font-semibold leading-none" style={{ fontSize: bigPx }}>
          {m.range}
        </span>
        <span className={cn("text-[length:var(--fs-type-label)] font-semibold tracking-hud-tag", PHASE_CLASS[m.phaseTone])}>{m.phase}</span>
      </div>
      {m.recovery ? <div className="text-[12px] text-hud-coast">{m.recovery}</div> : null}
      {m.hold ? (
        <div className="text-[12px] text-hud-warn" data-testid="follow-hold">
          {m.hold}
        </div>
      ) : null}
      {m.source ? (
        <div className="text-[12px] text-hud-coast" data-testid="follow-subject-source">
          {m.source}
        </div>
      ) : null}
      {m.height ? (
        <div className="flex flex-col text-[12px]" data-testid="follow-height-lowered">
          <span className="text-hud-warn">{m.height.text}</span>
          {m.height.reason ? <span className="text-hud-ink-2">{m.height.reason}</span> : null}
        </div>
      ) : null}
      {m.overhead ? <div className="text-[12px] text-hud-ink-2" data-testid="follow-overhead-ahead">{m.overhead}</div> : null}
      <div className="flex items-center gap-[8px]">
        <svg width={160} height={10} className="shrink-0" aria-hidden>
          <rect x={0} y={3} width={160} height={4} rx={2} fill="var(--hud-hair)" />
          {m.bar && m.bar.lo !== null && m.bar.hi !== null ? (
            <rect x={m.bar.lo * 160} y={3} width={Math.max(1, (m.bar.hi - m.bar.lo) * 160)} height={4} rx={2} fill="var(--hud-track)" />
          ) : null}
          {m.bar ? <rect x={m.bar.tick * 160 - 1} y={0} width={2} height={10} fill="var(--hud-ink)" /> : null}
        </svg>
        <span className="whitespace-nowrap text-[12px] text-hud-ink-2">{m.interval ?? "—"}</span>
      </div>
      {full ? (
        <>
          <div className="text-[12px] text-hud-ink-2">{m.geometry}</div>
          <div className="flex flex-wrap items-center gap-[6px] text-[length:var(--fs-type-label)]">
            {m.cues.map((c) => (
              <span
                key={c.label}
                className={cn(
                  "rounded border border-hud-hair px-[5px]",
                  c.lit ? "bg-hud-glass text-hud-ink" : "text-hud-muted line-through",
                )}
              >
                {c.label}
              </span>
            ))}
            <span className={m.latencyWarn ? "text-hud-warn" : "text-hud-ink-2"}>{m.latency}</span>
            {m.mode ? <span className="text-hud-ink-2">{m.mode}</span> : null}
          </div>
        </>
      ) : null}
      <div className="text-[12px] text-hud-ink-2" data-testid="follow-tuned-speed">
        {specText("follow.tuned_speed")}
      </div>
    </div>
  );
}
