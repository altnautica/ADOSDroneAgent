// A ground station's drones as its cockpit sees them, read once a second while
// something shows them.

import { create } from "zustand";

import type { FleetMember, FleetMembers } from "@ados/web-shared/api/fleet-links.ts";

interface FleetState {
  /** The last answer; null before the first one. */
  fleet: FleetMembers | null;
  pickerOpen: boolean;
  openPicker: () => void;
  closePicker: () => void;
}

export const useFleetStore = create<FleetState>((set) => ({
  fleet: null,
  pickerOpen: false,
  openPicker: () => set({ pickerOpen: true }),
  closePicker: () => set({ pickerOpen: false }),
}));

/** The member the station has selected, or null with none. */
export function selectedMember(fleet: FleetMembers | null): FleetMember | null {
  return fleet?.members.find((m) => m.device_id === fleet.selected) ?? null;
}
