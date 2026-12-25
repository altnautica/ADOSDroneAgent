// "Change target?": asked under the follow strip when a drag, a Lock or a
// Follow picks another target while the drone is following one, since the
// drone moves to whatever is locked. Modal-free like the waiting prompt; the
// two never show together, because a follow waiting for the operator asked for
// the pick itself.

import { useSettingsStore } from "@/stores/settings-store";
import { useTargetChangeStore } from "@/stores/target-change-store";
import type { WidthClass } from "@/lib/cockpit-layout";
import { railButtonPx } from "@/lib/follow-rail";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";

export function ChangeTargetPrompt({ widthClass }: { widthClass: WidthClass }) {
  const open = useTargetChangeStore((s) => s.confirm !== null);
  const answer = useTargetChangeStore((s) => s.answer);
  const glove = useSettingsStore((s) => s.glove);
  if (!open) return null;

  const size = railButtonPx(widthClass, glove);
  const tv = widthClass === "tv";
  return (
    <div
      role="alertdialog"
      aria-labelledby="change-target-title"
      data-zone="change_target"
      className="chrome-panel pointer-events-auto flex max-w-[min(100%,720px)] flex-col gap-[8px] border border-hud-warn/70 p-[10px]"
    >
      <div className="flex flex-col gap-[2px]">
        <span id="change-target-title" className={cn("font-semibold text-hud-ink", tv ? "text-[20px]" : "text-[15px]")}>
          {specText("follow.change_target.title")}
        </span>
        <span className={cn("text-hud-ink-2", tv ? "text-[16px]" : "text-[13px]")}>{specText("follow.change_target.message")}</span>
      </div>
      <div className="flex flex-wrap gap-[6px]">
        {([true, false] as const).map((change) => (
          <button
            key={String(change)}
            type="button"
            // A tap leaves focus where it was, so Space stays the Pause key.
            onMouseDown={(e) => e.preventDefault()}
            onClick={() => void answer(change)}
            style={{ minHeight: size, minWidth: size * 2 }}
            className={cn(
              "rounded-md border px-[10px] font-semibold hover:bg-hud-hair",
              tv ? "text-[16px]" : "text-[13px]",
              change ? "border-hud-warn text-hud-warn" : "border-hud-hair text-hud-ink",
            )}
          >
            {specText(change ? "follow.change_target.confirm" : "follow.change_target.keep")}
          </button>
        ))}
      </div>
    </div>
  );
}
