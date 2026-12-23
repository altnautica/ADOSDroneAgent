// The Profile settings page: the profile and ground-station role draft, its
// dirty rule and the apply payload. Workstation and compute are detected,
// never chosen here.

import type { SetupStatus } from "../agent-api.generated";
import type { ApplyPayload, ApplyProfile } from "../api/apply-actions";
import type { GroundRole } from "../api/types";

export const PROFILE_OPTIONS = [
  { value: "drone", labelKey: "settings.profile.droneLabel", descriptionKey: "settings.profile.droneDescription" },
  {
    value: "ground_station",
    labelKey: "settings.profile.groundStationLabel",
    descriptionKey: "settings.profile.groundStationDescription",
  },
  { value: "visor", labelKey: "settings.profile.visorLabel", descriptionKey: "settings.profile.visorDescription" },
] as const satisfies readonly { value: ApplyProfile; labelKey: string; descriptionKey: string }[];

export const ROLE_OPTIONS = [
  { value: "direct", labelKey: "settings.profile.directLabel", descriptionKey: "settings.profile.directDescription" },
  { value: "relay", labelKey: "settings.profile.relayLabel", descriptionKey: "settings.profile.relayDescription" },
  {
    value: "receiver",
    labelKey: "settings.profile.receiverLabel",
    descriptionKey: "settings.profile.receiverDescription",
  },
] as const satisfies readonly { value: GroundRole; labelKey: string; descriptionKey: string }[];

/** How the node came to its profile, as the setup status reports it. */
export const PROFILE_SOURCE_KEY = {
  detected: "settings.profile.source.detected",
  tiebreaker: "settings.profile.source.tiebreaker",
  override: "settings.profile.source.override",
  default: "settings.profile.source.default",
  user: "settings.profile.source.user",
} as const satisfies Record<SetupStatus["profile_source"], string>;

export interface ProfileDraft {
  profile: ApplyProfile;
  role: GroundRole;
}

/** The form's state: no profile is picked on a node whose own profile is not
 *  one of the options. */
export interface ProfileForm {
  profile: ApplyProfile | null;
  role: GroundRole;
}

/** The role only counts on a ground station. */
export function profileDirty(draft: ProfileForm, initial: ProfileForm): boolean {
  return (
    draft.profile !== null &&
    (draft.profile !== initial.profile || (draft.profile === "ground_station" && draft.role !== initial.role))
  );
}

/** The apply body; `force` is set only on the armed-override retry. Always
 *  with the restart: a profile change takes effect only once the agent has
 *  moved its services, and leaving that to a later plain restart left the old
 *  profile's services enabled. */
export function profilePayload(draft: ProfileDraft, force: boolean): ApplyPayload {
  return {
    profile: {
      profile: draft.profile,
      ground_role: draft.profile === "ground_station" ? draft.role : undefined,
      auto_restart: true,
    },
    force: force || undefined,
  };
}
