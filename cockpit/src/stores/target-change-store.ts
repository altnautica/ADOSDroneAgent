// The pick waiting for the operator's "Change target?" answer: made while the
// drone follows someone else, so it is not sent until confirmed. One at a time;
// a newer pick replaces the one still open.

import { create } from "zustand";

interface TargetChangeState {
  /** Sends the pick; null while nothing waits. */
  confirm: (() => Promise<unknown>) | null;
  ask: (confirm: () => Promise<unknown>) => void;
  /** Close the question and, on a yes, send the pick. */
  answer: (change: boolean) => Promise<void>;
}

export const useTargetChangeStore = create<TargetChangeState>((set, get) => ({
  confirm: null,
  ask: (confirm) => set({ confirm }),
  answer: async (change) => {
    const { confirm } = get();
    set({ confirm: null });
    if (change) await confirm?.();
  },
}));
