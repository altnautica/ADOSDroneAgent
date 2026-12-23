// The saved settings that wait for a restart. Kept outside the pages and across
// reloads, so the banner that offers the restart stays until it happened or
// the operator put it aside.

import { create } from "zustand";
import { persist } from "zustand/middleware";

import { loadConfigSchema } from "@ados/web-shared/config-schema.ts";
import { restartPlan } from "@ados/web-shared/settings/restart.ts";

interface RestartState {
  /** Dotted config keys, in the order they were saved. */
  keys: string[];
  /** Services restarted since the last of them was saved. */
  done: string[];
  note: (key: string) => void;
  restarted: (unit: string) => void;
  clear: () => void;
}

export const useRestartStore = create<RestartState>()(
  persist(
    (set) => ({
      keys: [],
      done: [],
      note: (key) => set((s) => ({ keys: [...s.keys.filter((k) => k !== key), key], done: [] })),
      restarted: (unit) => set((s) => (s.keys.length === 0 ? s : { done: [...s.done, unit] })),
      clear: () => set({ keys: [], done: [] }),
    }),
    { name: "ados.restart" },
  ),
);

/** Remember a saved key when the agent says a restart applies it. Without the
 *  schema nothing is known to wait, so nothing is claimed. */
export function noteSaved(key: string): void {
  loadConfigSchema()
    .then((schema) => {
      const plan = restartPlan(schema, [key], null);
      if (plan.node || plan.units.length > 0) useRestartStore.getState().note(key);
    })
    .catch(() => undefined);
}
