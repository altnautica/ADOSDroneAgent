// The inputs every skill gate reads, assembled from the status, flight,
// nav-stream (the drone's pilot state), pilot-link and extensions stores.
// "Commandable" means the node's own flight controller link (`fc_connected`):
// `POST /api/command` writes only the local MAVLink socket, so a ground
// station relaying another aircraft cannot command it from here, and its
// skills say so. `skillContextNow()` reads the same inputs outside React (the
// runner and the cockpit actions).

import { useShallow } from "zustand/react/shallow";

import { useNow } from "@/hooks/use-now";
import { usePilotLinkStore } from "@/lib/pilot-link";
import type { FcView } from "@/lib/fc-failsafe";
import { PILOT_FRESH_MS, pilotFliesFirmware, type SkillContext } from "@/lib/skills";
import { useExtensionsStore } from "@/stores/extensions-store";
import { useFlightStore } from "@/stores/flight-store";
import { useNavStreamStore, type NavStreamState } from "@/stores/nav-stream-store";
import { useStatusStore } from "@/stores/status-store";
import { uplinkHeldReason, uplinkView } from "@ados/web-shared/api/uplink-handover.ts";

export const RELAYED_LINK_REASON = "Commands go through the drone's link";

interface ContextInputs {
  fcConnected: boolean;
  live: boolean;
  armed: boolean;
  lastArmed: boolean | null;
  relayed: boolean;
  pilot: NavStreamState["pilot"];
  pilotLinkOpen: boolean;
  reported: SkillContext["reported"];
  pending: SkillContext["pending"];
  fc: FcView;
  now: number;
  /** Why commands are refused while a phone holds this ground station's
   *  uplink (`uplinkHeldReason`), else null. */
  uplinkHeld: string | null;
}

function buildContext(i: ContextInputs): SkillContext {
  const p = i.pilot;
  // A box in standby only receives: nothing it would send reaches the fleet,
  // so no command or pilot route is offered, and the reason says who holds it.
  const held = i.uplinkHeld !== null;
  return {
    fcConnected: i.fcConnected && !held,
    live: i.live,
    armed: i.armed,
    lastArmed: i.lastArmed,
    linkReason: i.uplinkHeld ?? (!i.fcConnected && i.relayed ? RELAYED_LINK_REASON : undefined),
    pilot: p
      ? {
          // Unknown stays unknown: the gate reads it as possibly airborne.
          armed: p.data.armed,
          landed: p.data.landed,
          vehicleClass: p.data.vehicleClass,
          fcFailsafe: p.data.fcFailsafe,
          fliesFirmware: pilotFliesFirmware(p.data),
          fresh: i.now - p.at < PILOT_FRESH_MS,
        }
      : null,
    pilotLinkOpen: i.pilotLinkOpen && !held,
    reported: i.reported,
    pending: i.pending,
    fc: i.fc,
    now: i.now,
  };
}

/** The skill context now, outside React. */
export function skillContextNow(): SkillContext {
  const flight = useFlightStore.getState();
  const ext = useExtensionsStore.getState();
  return buildContext({
    fcConnected: useStatusStore.getState().status?.fc_connected === true,
    live: flight.live,
    armed: flight.telemetry?.armed === true,
    lastArmed: flight.armedAtLastLive,
    relayed: flight.relayed,
    pilot: useNavStreamStore.getState().pilot,
    pilotLinkOpen: usePilotLinkStore.getState().link === "connected",
    reported: ext.reported,
    pending: ext.pending,
    fc: { mode: flight.telemetry?.mode ?? null, systemStatus: flight.telemetry?.system_status ?? null },
    now: Date.now(),
    uplinkHeld: uplinkHeldReason(uplinkView(useStatusStore.getState().status?.uplink)),
  });
}

export function useSkillContext(): SkillContext {
  const fcConnected = useStatusStore((s) => s.status?.fc_connected === true);
  const uplinkHeld = useStatusStore((s) => uplinkHeldReason(uplinkView(s.status?.uplink)));
  const flight = useFlightStore(
    useShallow((s) => ({
      live: s.live,
      armed: s.telemetry?.armed === true,
      lastArmed: s.armedAtLastLive,
      relayed: s.relayed,
      mode: s.telemetry?.mode ?? null,
      systemStatus: s.telemetry?.system_status ?? null,
    })),
  );
  const pilot = useNavStreamStore((s) => s.pilot);
  const pilotLinkOpen = usePilotLinkStore((s) => s.link === "connected");
  const { reported, pending } = useExtensionsStore(useShallow((s) => ({ reported: s.reported, pending: s.pending })));
  // Freshness (the pilot's 2 s, a plugin's 3 s) ages with the clock.
  const now = useNow(1000);
  const { mode, systemStatus, ...rest } = flight;
  return buildContext({ fcConnected, ...rest, pilot, pilotLinkOpen, reported, pending, fc: { mode, systemStatus }, now, uplinkHeld });
}
