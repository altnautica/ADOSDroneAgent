// The 48px drill-down rows for the Settings tree. One `PathRow` renders any
// config leaf or group from its JSON value + the config schema: an object drills
// in, a safe boolean flips inline, a list is shown read-only (the config PUT
// writes scalar leaves only), a secret never shows its value, and every other
// scalar opens its touch editor. A reboot-gated path carries a small "restart"
// chip so the operator sees the cost before they open it.

import { useState } from "react";
import { ChevronRight, List } from "lucide-react";
import { useTranslation } from "react-i18next";

import { markRebootPending, type WriteResult } from "@/stores/config-store";
import type { AgentConfig, ConfigValue } from "@/lib/types";
import { formatDisplayValue, getAtPath, isGroup, isReadOnly, prettify, widgetKind } from "@/lib/settings-schema";
import { isSecret, leafAt, needsReboot, type ConfigSchema } from "@ados/web-shared/config-schema.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { Toggle } from "@/components/settings/widgets";

/** A small accent chip saying when a saved change takes effect. */
function WhenChip({ schema, path }: { schema: ConfigSchema; path: string }) {
  const { t } = useTranslation();
  const upgrade = leafAt(schema, path)?.upgrade ?? false;
  if (!upgrade && !needsReboot(schema, path)) return null;
  return (
    <span className="rounded-full bg-warn/20 px-[0.4rem] py-[0.05rem] text-[0.85rem] font-medium text-warn">
      {t(upgrade ? "cockpit.settingsSections.tree.upgrade" : "cockpit.settingsSections.tree.restart")}
    </span>
  );
}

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

  if (value === undefined) return null; // not present on this profile — skip

  const name = label ?? prettify(path.split(".").pop() ?? path);
  const reboot = needsReboot(schema, path);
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
        <div className="flex min-w-0 items-center gap-[0.5rem]">
          <span className="truncate text-[0.9rem] text-surface-foreground">{name}</span>
          <WhenChip schema={schema} path={path} />
        </div>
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
          {value === "" ? t("cockpit.settingsSections.tree.autoDetect") : formatDisplayValue(secret, value)}
        </span>
      </div>
    );
  }

  // ── a boolean → inline flip. The flip persists immediately; a reboot-gated
  // path raises the pending banner afterwards (the toggle shows the stored
  // value honestly, the banner says it needs a reboot to take effect). ──
  if (kind === "toggle") {
    const shownOn = optimistic ?? (value as boolean);
    const flip = async (next: boolean) => {
      if (busy) return;
      setOptimistic(next);
      setBusy(true);
      setFlash(null);
      const r = await write(path, next ? "true" : "false");
      setBusy(false);
      setOptimistic(null);
      if (!r.ok) {
        setFlash(r.error ?? "write failed");
        window.setTimeout(() => setFlash(null), 4000);
      } else if (reboot) {
        markRebootPending(path);
      }
    };
    return (
      <div className="flex items-center justify-between gap-[0.6rem] rounded-md bg-input/30 px-[0.7rem] py-[0.35rem]">
        <div className="min-w-0">
          <div className="flex items-center gap-[0.4rem]">
            <span className="truncate text-[0.9rem] text-surface-foreground">{name}</span>
            <WhenChip schema={schema} path={path} />
          </div>
          {flash ? <div className="truncate text-[0.85rem] text-err">{flash}</div> : null}
        </div>
        <Toggle on={shownOn} onChange={flip} label={name} disabled={busy} />
      </div>
    );
  }

  // ── everything else (enum / number / text / reboot-gated bool) → editor ──
  return (
    <button
      type="button"
      onClick={() => onEdit(path)}
      className="touch-target flex w-full items-center justify-between gap-[0.6rem] rounded-md bg-input/30 px-[0.7rem] py-[0.4rem] text-left hover:bg-muted active:bg-muted"
    >
      <div className="flex min-w-0 items-center gap-[0.5rem]">
        <span className="truncate text-[0.9rem] text-surface-foreground">{name}</span>
        <WhenChip schema={schema} path={path} />
      </div>
      <div className="flex min-w-0 shrink items-center gap-[0.4rem]">
        <span
          className={cn(
            "truncate text-right font-mono text-[0.85rem]",
            value === null || value === "" ? "text-muted-foreground" : "text-hud-primary",
          )}
        >
          {formatDisplayValue(secret, value)}
        </span>
        <ChevronRight className="h-[1.2rem] w-[1.2rem] shrink-0 text-muted-foreground" aria-hidden />
      </div>
    </button>
  );
}
