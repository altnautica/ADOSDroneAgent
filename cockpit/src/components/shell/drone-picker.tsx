// Which drone this ground station's cockpit, controller and screens follow. Any
// registered drone can be chosen, whatever link it is on. Moving the controls off
// an armed drone asks first: whoever holds the sticks stops flying it.

import { Plane } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Dialog } from "@/components/ui/dialog";
import { ListItem } from "@/components/ui/list-item";
import { Sheet } from "@/components/ui/sheet";
import { usePadStatus } from "@/hooks/use-gamepad";
import { asksBeforeLeaving, linkOf } from "@/lib/fleet-picture";
import { useControlsStore } from "@/stores/controls-store";
import { selectedMember, useFleetStore } from "@/stores/fleet-store";
import { ApiError, errorDetail } from "@ados/web-shared/api-fetch.ts";
import { selectFleetDrone, STICKS_IN_USE, type FleetMember } from "@ados/web-shared/api/fleet-links.ts";
import { toast } from "@ados/web-shared/api/toast.ts";
import { DASH, fmtPct } from "@ados/web-shared/format.ts";
import "@ados/web-shared/i18n.ts";

/** Whether `err` is the station asking for a confirmation. */
function wantsConfirm(err: unknown): boolean {
  if (!(err instanceof ApiError) || err.status !== 409) return false;
  const body = err.body as { detail?: { error?: { code?: string } } } | null;
  return body?.detail?.error?.code === STICKS_IN_USE;
}

function DroneRow({ member, selected, onPick }: { member: FleetMember; selected: boolean; onPick: () => void }) {
  const { t } = useTranslation();
  const armed = member.armed == null ? DASH : t(member.armed ? "cockpit.drones.armed" : "cockpit.drones.disarmed");
  return (
    <ListItem
      headline={member.name}
      supporting={`${t(`cockpit.drones.link.${linkOf(member)}`)} · ${t("cockpit.drones.battery", { pct: fmtPct(member.battery_pct) })}`}
      icon={Plane}
      trailing={<span className={member.armed ? "text-warn" : "text-muted-foreground"}>{armed}</span>}
      selected={selected}
      onClick={onPick}
    />
  );
}

function PickerSheet({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const fleet = useFleetStore((s) => s.fleet);
  const pad = usePadStatus().connected;
  const onscreen = useControlsStore((s) => s.onscreenSticks);
  const [asking, setAsking] = useState<FleetMember | null>(null);
  const [busy, setBusy] = useState(false);
  const current = selectedMember(fleet);

  const select = async (member: FleetMember, confirm: boolean) => {
    if (busy) return;
    if (!confirm && asksBeforeLeaving(current, member.device_id, pad || onscreen)) {
      setAsking(member);
      return;
    }
    setBusy(true);
    try {
      await selectFleetDrone(member.device_id, confirm);
      onClose();
    } catch (err) {
      if (!confirm && wantsConfirm(err)) setAsking(member);
      else toast.err(err instanceof ApiError ? errorDetail(err.body, err.message) : String(err));
    } finally {
      setBusy(false);
    }
  };

  if (asking) {
    const names = { from: current?.name ?? t("cockpit.drones.current"), to: asking.name };
    return (
      <Dialog
        title={t("cockpit.drones.leaveTitle", names)}
        onDismiss={() => setAsking(null)}
        initialFocus="dismiss"
        dismiss={
          <button type="button" onClick={() => setAsking(null)} className="touch-target rounded-lg px-[0.9rem] text-[0.85rem] text-muted-foreground hover:text-foreground">
            {t("cockpit.drones.leaveStay", names)}
          </button>
        }
        confirm={
          <button
            type="button"
            disabled={busy}
            onClick={() => void select(asking, true)}
            className="touch-target rounded-lg border border-warn bg-warn/20 px-[0.9rem] text-[0.85rem] font-semibold text-warn"
          >
            {t("cockpit.drones.leaveGo", names)}
          </button>
        }
      >
        {t("cockpit.drones.leaveBody", names)}
      </Dialog>
    );
  }

  return (
    <Sheet title={t("cockpit.drones.title")} onDismiss={onClose}>
      {fleet && fleet.members.length > 0 ? (
        <div className="flex flex-col gap-[4px]">
          {fleet.members.map((m) => (
            <DroneRow key={m.device_id} member={m} selected={m.device_id === fleet.selected} onPick={() => void select(m, false)} />
          ))}
        </div>
      ) : (
        <p className="text-[0.9rem] text-muted-foreground">{t(fleet ? "cockpit.drones.none" : "cockpit.drones.loading")}</p>
      )}
    </Sheet>
  );
}

/** The picker, while it is open. */
export function DronePicker() {
  const open = useFleetStore((s) => s.pickerOpen);
  const close = useFleetStore((s) => s.closePicker);
  return open ? <PickerSheet onClose={close} /> : null;
}

/** The selected drone's name, which opens the picker. */
export function DronePickerButton({ className }: { className?: string }) {
  const { t } = useTranslation();
  const open = useFleetStore((s) => s.openPicker);
  const name = useFleetStore((s) => selectedMember(s.fleet)?.name ?? null);
  return (
    <button type="button" onClick={open} aria-label={t("cockpit.drones.title")} className={className}>
      <Plane className="h-[1.1em] w-[1.1em] shrink-0" aria-hidden />
      <span className="truncate">{name ?? t("cockpit.drones.choose")}</span>
    </button>
  );
}
