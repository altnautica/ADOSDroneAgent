// The pre-flight checklist, which gates the first arm of a session: the
// pilot's readiness items, the flight controller's own pre-arm checks (its
// PreArm/Arm texts from the last 10 s), the vehicle link, GNSS, battery and
// home from the telemetry, the controller (when ADOS Pilot flies the sticks)
// and on-board storage (`usePreflightItems`). A failing blocker keeps "Checks
// done" disabled; warnings are shown and accepted by passing. A stale pilot
// state's items read not reported and fail, so a frozen frame never passes
// the first arm. A failing airframe balance item offers "I rebalanced it",
// which clears the airframe the pilot learned (its answer shows on the ack
// line).

import { CircleAlert, CircleCheck, CircleX } from "lucide-react";

import { Sheet } from "@/components/ui/sheet";
import { usePreflightItems } from "@/hooks/use-preflight-items";
import { fixBatteryFailsafe } from "@/lib/aircraft-setup";
import { checklistPassable } from "@/lib/cockpit-flow";
import { sendPilotAction } from "@/lib/pilot-link";
import { BATTERY_FAILSAFE_FIX_KEY } from "@ados/web-shared/hud/battery-failsafe-fix.ts";
import { AIRFRAME_RESET_ACTION, AIRFRAME_RESET_KEY } from "@ados/web-shared/hud/liftoff.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { useConfirmStore } from "@/stores/confirm-store";
import { usePreflightStore } from "@/stores/preflight-store";

/** "I rebalanced it": the pilot forgets the airframe it learned; the answer
 *  shows on the cockpit's ack line. */
function resetAirframe(): void {
  void sendPilotAction(AIRFRAME_RESET_ACTION).then((r) => {
    const label = specText(AIRFRAME_RESET_KEY);
    useConfirmStore.getState().setAck(r.ok ? { text: label, kind: "ok" } : { text: `${label}: ${refusalText(r.err)}`, kind: "err" });
  });
}

export function PreflightSheet() {
  const pass = usePreflightStore((s) => s.pass);
  const dismiss = usePreflightStore((s) => s.dismiss);
  const items = usePreflightItems();

  const ok = checklistPassable(items);
  return (
    <Sheet
      title={specText("flow.preflight.title")}
      onDismiss={dismiss}
      footer={
        <button
          type="button"
          onClick={pass}
          disabled={!ok}
          data-testid="preflight-pass"
          className="min-h-[56px] w-full rounded-lg border border-primary bg-primary/25 text-[0.95rem] font-semibold disabled:opacity-45"
        >
          {specText(ok ? "flow.preflight.done" : "flow.preflight.fix")}
        </button>
      }
    >
      <ul className="flex flex-col gap-[0.25rem] py-[0.4rem]" data-testid="preflight-list">
        {items.map((i) => (
          <li key={i.id} className="flex min-h-[48px] items-center gap-[0.5rem] text-[0.85rem]">
            {i.state === "pass" ? (
              <CircleCheck className="h-[1.1rem] w-[1.1rem] shrink-0 text-ok" aria-label={specText("setup.result.pass")} />
            ) : i.state === "warn" ? (
              <CircleAlert className="h-[1.1rem] w-[1.1rem] shrink-0 text-warn" aria-label={specText("setup.result.warn")} />
            ) : (
              <CircleX className="h-[1.1rem] w-[1.1rem] shrink-0 text-err" aria-label={specText("setup.result.fail")} />
            )}
            <span>{i.label}</span>
            {i.fix === "battery_failsafe" ? (
              <button
                type="button"
                onClick={() => {
                  dismiss();
                  fixBatteryFailsafe();
                }}
                data-testid="preflight-fix-battery-failsafe"
                className="ml-auto min-h-[48px] shrink-0 rounded-md border border-primary px-[0.6rem] text-[0.85rem] font-semibold focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary"
              >
                {specText(BATTERY_FAILSAFE_FIX_KEY)}
              </button>
            ) : i.fix === "airframe_reset" ? (
              <button
                type="button"
                onClick={resetAirframe}
                data-testid="preflight-airframe-reset"
                className="ml-auto min-h-[48px] shrink-0 rounded-md border border-primary px-[0.6rem] text-[0.85rem] font-semibold focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary"
              >
                {specText(AIRFRAME_RESET_KEY)}
              </button>
            ) : null}
          </li>
        ))}
      </ul>
    </Sheet>
  );
}
