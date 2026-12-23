// Under a setting: which restart applies a change to it ("Applies after the
// video service restarts"). Nothing for a setting that applies at once. Muted:
// most rows of some pages carry one, and nothing waits until a change is saved.

import { RotateCw } from "lucide-react";

import { useConfigSchema } from "@ados/web-shared/config-schema.ts";
import { restartNote } from "@ados/web-shared/settings/restart.ts";

export function RestartMark({ configKey }: { configKey: string }) {
  const { schema } = useConfigSchema();
  const note = restartNote(schema, configKey);
  if (!note) return null;
  return (
    <div className="flex items-start gap-[0.3rem] text-[0.85rem] text-muted-foreground">
      <RotateCw className="mt-[0.2rem] h-[0.8rem] w-[0.8rem] shrink-0" aria-hidden />
      <span className="min-w-0 break-words">{note}</span>
    </div>
  );
}
