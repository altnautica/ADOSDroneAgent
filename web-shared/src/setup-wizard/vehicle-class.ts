// The vehicle class the setup engine detected, in the operator's language.

import type { TFunction } from "i18next";

/** The vehicle class in words (`setupWizard.vehicleClass.*`), else as sent. */
export function vehicleClassLabel(t: TFunction, cls: string | null): string | null {
  return cls === "multirotor" || cls === "fixedwing" || cls === "vtol" ? t(`setupWizard.vehicleClass.${cls}`) : cls;
}
