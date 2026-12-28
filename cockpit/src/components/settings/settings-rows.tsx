// The 48px drill-down rows for the Settings tree. One `PathRow` renders any
// config leaf or group from its JSON value + the config schema: an object drills
// in, a boolean flips inline, a list is shown read-only (the config PUT
// writes scalar leaves only), a secret never shows its value, and every other
// scalar opens its touch editor. A setting that waits for a restart says so
// under its name, so the operator sees the cost before they change it.

import { useState } from "react";
import { ChevronRight, List } from "lucide-react";
import { useTranslation } from "react-i18next";

import { noteSaved, saveError, type WriteResult } from "@/stores/config-store";
import type { AgentConfig, ConfigValue } from "@/lib/types";
import { emptyIsAutomatic, formatDisplayValue, getAtPath, isGroup, isReadOnly, widgetKind } from "@/lib/settings-schema";
import { isSecret, type ConfigSchema } from "@ados/web-shared/config-schema.ts";
import { askFirst } from "@ados/web-shared/settings/ask-first.ts";
import { configKeyLabel } from "@ados/web-shared/settings/config-words.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { RestartMark } from "@/components/settings/restart-mark";
import { useQuestion } from "@/components/settings/sections/section-hooks";
import { Toggle } from "@/components/settings/widgets";

interface PathRowProps {
  path: string;
  config: AgentConfig | null;
  schema: ConfigSchema;
  onDrill: (path: string) => void;
  onEdit: (path: string) => void;
  write: (path: string, value: string) => Promise<WriteResult>;
  /** Override the row's label (curated groups may want a friendlier one). */
  label?: string;
}

/** Render one config path as a drill / toggle / editor row. Returns null when
 *  the path is absent on this profile (a curated leaf that does not exist). */
export function PathRow({ path, config, schema, onDrill, onEdit, write, label }: PathRowProps) {
  const { t } = useTranslation();
  const value = getAtPath(config, path);
  const [busy, setBusy] = useState(false);
  const [flash, setFlash] = useState<string | null>(null);
  const [optimistic, setOptimistic] = useState<boolean | null>(null);
  const { ask, dialog } = useQuestion();

  if (value === undefined) return null; // not present on this profile — skip

  const name = label ?? configKeyLabel(path);
  const kind = widgetKind(schema, path, value);
  const secret = isSecret(schema, path);

  // ── an object → a group drill row ──
  if (isGroup(value)) {
    const count = Object.keys(value).length;
    return (
      <button
        type="button"
        onClick={() => onDrill(path)}
        className="touch-target flex w-full items-center justify-between gap-[0.6rem] rounded-md bg-input/30 px-[0.7rem] py-[0.4rem] text-left hover:bg-muted active:bg-muted"
      >
        <span className="min-w-0 truncate text-[0.9rem] text-surface-foreground">{name}</span>
        <div className="flex shrink-0 items-center gap-[0.4rem] text-muted-foreground">
          <span className="text-[0.85rem]">{t("cockpit.settingsSections.tree.fields", { count })}</span>
          <ChevronRight className="h-[1.2rem] w-[1.2rem]" aria-hidden />
        </div>
      </button>
    );
  }

  // ── a list → read-only (the config PUT writes scalar leaves only) ──
  if (kind === "list") {
    const arr = value as ConfigValue[];
    return (
      <div className="flex items-center justify-between gap-[0.6rem] rounded-md bg-input/20 px-[0.7rem] py-[0.4rem]">
        <div className="flex min-w-0 items-center gap-[0.5rem]">
          <List className="h-[1rem] w-[1rem] shrink-0 text-muted-foreground" aria-hidden />
          <div className="min-w-0">
            <div className="truncate text-[0.9rem] text-surface-foreground">{name}</div>
            <div className="break-words text-[0.85rem] text-muted-foreground">{t("cockpit.settingsSections.tree.listHint")}</div>
          </div>
        </div>
        <span className="shrink-0 font-mono text-[0.85rem] text-muted-foreground">
          {t("cockpit.settingsSections.tree.items", { count: arr.length })}
        </span>
      </div>
    );
  }

  // ── read-only (surfaced by GET but not writable via PUT, e.g. board_override) ──
  if (isReadOnly(path)) {
    return (
      <div className="flex items-center justify-between gap-[0.6rem] rounded-md bg-input/20 px-[0.7rem] py-[0.4rem]">
        <div className="min-w-0">
          <div className="truncate text-[0.9rem] text-surface-foreground">{name}</div>
          <div className="break-words text-[0.85rem] text-muted-foreground">{t("cockpit.settingsSections.tree.readOnly")}</div>
        </div>
        <span className="shrink-0 font-mono text-[0.85rem] text-muted-foreground">
          {value === "" && emptyIsAutomatic(path) ? t("cockpit.settingsSections.tree.autoDetect") : formatDisplayValue(secret, value)}
        </span>
      </div>
    );
  }

  // ── a boolean → inline flip, asked first where the change is risky. The flip
  // persists immediately; a path a restart applies raises the pending banner
  // afterwards (the toggle shows the stored value, the banner says it waits). ──
  if (kind === "toggle") {
    const shownOn = optimistic ?? (value as boolean);
    const flip = async (next: boolean) => {
      if (busy || !(await ask(askFirst(path, next)))) return;
      setOptimistic(next);
      setBusy(true);
      setFlash(null);
      const r = await write(path, next ? "true" : "false");
      setBusy(false);
      setOptimistic(null);
      if (r.ok) noteSaved(path);
      else setFlash(saveError(r));
    };
    return (
      <div className="flex items-center justify-between gap-[0.6rem] rounded-md bg-input/30 px-[0.7rem] py-[0.35rem]">
        <div className="min-w-0">
          <div className="truncate text-[0.9rem] text-surface-foreground">{name}</div>
          <RestartMark configKey={path} />
          {flash ? (
            <div role="alert" className="break-words text-[0.85rem] text-err">
              {flash}
            </div>
          ) : null}
        </div>
        <Toggle on={shownOn} onChange={(next) => void flip(next)} label={name} disabled={busy} />
        {dialog}
      </div>
    );
  }

  // ── everything else (enum / number / text) → editor ──
  return (
    <button
      type="button"
      onClick={() => onEdit(path)}
      className="touch-target flex w-full items-center justify-between gap-[0.6rem] rounded-md bg-input/30 px-[0.7rem] py-[0.4rem] text-left hover:bg-muted active:bg-muted"
    >
      <div className="min-w-[45%] shrink-0">
        <div className="truncate text-[0.9rem] text-surface-foreground">{name}</div>
        <RestartMark configKey={path} />
      </div>
      <div className="flex min-w-0 shrink items-center gap-[0.4rem]">
        <span
          className={cn(
            "truncate text-right font-mono text-[0.85rem]",
            value === null || value === "" ? "text-muted-foreground" : "text-primary",
          )}
        >
          {formatDisplayValue(secret, value)}
        </span>
        <ChevronRight className="h-[1.2rem] w-[1.2rem] shrink-0 text-muted-foreground" aria-hidden />
      </div>
    </button>
  );
}
