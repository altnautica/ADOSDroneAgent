// The Home place card of the confined-place profile. The dashboard has no
// Launch sheet (it hands launching to the cockpit) and no pilot settings page,
// so the place-class picker sits on the Home vehicle status, beside the
// countdown card's other pilot actions: Open / Confined space with the explain
// line (the obstacle margin the pilot flies), the "Confined" badge, and the
// pilot's route check of the loaded mission. A press sends
// `place_class:<class>` over the page's pilot link; the pilot refuses it while
// armed (or, with no RC transmitter, refuses Confined), and the refusal reads
// through the refusal table. With no RC transmitter the card also carries the
// "No RC" badge and the line saying what stops the drone.

import type { PilotActionOutcome } from "@ados/web-shared/pilot-wire.ts";
import { PLACE_CLASSES, type PilotState, type PlaceClass } from "@ados/web-shared/hud/cockpit-frames.ts";
import { refusalText } from "@ados/web-shared/hud/refusal.ts";
import { noRcChipText, noRcStripText } from "@ados/web-shared/hud/no-rc.ts";
import { confinedChipText, placeClassAction, placeClassLabel, routeCheckReport, type RouteCheckReport } from "@ados/web-shared/hud/route-check.ts";
import { specText } from "@ados/web-shared/hud/spec-text.ts";
import { placeExplainLine, type PlaceMargins } from "@ados/web-shared/place-class.ts";

export interface PlaceOption {
  cls: PlaceClass;
  label: string;
  /** The pilot action the option sends. */
  action: string;
  selected: boolean;
}

export interface PlaceCardModel {
  title: string;
  options: PlaceOption[];
  explain: string;
  /** "Confined" while the pilot flies the confined profile, else null. */
  badge: string | null;
  routeCheck: RouteCheckReport | null;
  /** "No RC" while the drone flies with no RC transmitter, else null. */
  noRcBadge: string | null;
  /** What stops the drone and what a lost link ends in, with no RC. */
  noRcLine: string | null;
}

/** The card for a fresh pilot frame, or null with none. */
export function placeCard(pilot: PilotState | null, margins: PlaceMargins): PlaceCardModel | null {
  if (!pilot) return null;
  return {
    title: specText("flow.launch.place_class"),
    options: PLACE_CLASSES.map((cls) => ({ cls, label: placeClassLabel(cls), action: placeClassAction(cls), selected: cls === pilot.placeClass })),
    explain: placeExplainLine(pilot.placeClass, pilot, margins),
    badge: confinedChipText(pilot),
    routeCheck: routeCheckReport(pilot.routeCheck),
    noRcBadge: noRcChipText(pilot),
    noRcLine: noRcStripText(pilot),
  };
}

/** Send the class the operator picked; a class already in force sends
 *  nothing. Resolves to the refusal in words, or null. */
export async function choosePlace(option: PlaceOption, send: (action: string) => Promise<PilotActionOutcome>): Promise<string | null> {
  if (option.selected) return null;
  const r = await send(option.action);
  return r.ok ? null : `${option.label}: ${refusalText(r.err)}`;
}
