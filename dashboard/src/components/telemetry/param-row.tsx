// One parameter: its name over the catalog's label, range, unit and default,
// the live value, and the editor its metadata calls for. A number outside the
// catalog's range is refused where it is typed and never staged.

import { useState } from "react";
import { useTranslation } from "react-i18next";

import { EnumSelect } from "@/components/fc/enum-select";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { ParamMetadata } from "@ados/web-shared/api/param-metadata/index.ts";
import { nonDefault, outOfRange } from "@ados/web-shared/api/params-entry.ts";
import { formatParamValue, type ParamRow as Param } from "@ados/web-shared/api/params.ts";
import { toast } from "@ados/web-shared/api/toast.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";

import { displayValue } from "./param-display";

function NumberEditor({ name, value, meta, onCommit }: { name: string; value: number; meta?: ParamMetadata; onCommit: (v: number) => void }) {
  const { t } = useTranslation();
  // The text being typed; null shows the staged or live value.
  const [text, setText] = useState<string | null>(null);
  const typed = text === null || text.trim() === "" ? null : Number(text);
  const range = typed === null ? null : outOfRange(typed, meta);

  const commit = () => {
    if (text === null) return;
    setText(null);
    if (typed === null || !Number.isFinite(typed)) toast.err(t("cockpit.params.badNumber", { name }));
    else if (range) toast.err(t("cockpit.params.outOfRange", { name, min: range.min, max: range.max }));
    else onCommit(typed);
  };

  return (
    <Input
      type="number"
      step="any"
      min={meta?.range?.min}
      max={meta?.range?.max}
      aria-label={name}
      aria-invalid={range !== null}
      value={text ?? value}
      onChange={(e) => setText(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") commit();
        else if (e.key === "Escape") setText(null);
      }}
      className={cn("h-8 w-28 text-xs", range && "border-destructive")}
    />
  );
}

export function ParamListRow({
  row,
  staged,
  meta,
  onStage,
  onEditBits,
}: {
  row: Param;
  /** The staged value, or undefined when the row is unchanged. */
  staged: number | undefined;
  meta: ParamMetadata | undefined;
  onStage: (value: number) => void;
  onEditBits: () => void;
}) {
  const { t } = useTranslation();
  const value = staged ?? row.value;
  const def = nonDefault(value, meta);
  const range = meta?.range ? `${meta.range.min} … ${meta.range.max}` : null;
  const facts = [
    meta?.humanName,
    [range, meta?.units].filter(Boolean).join(" ") || null,
    def === null ? null : t("cockpit.params.nonDefault", { value: formatParamValue(def) }),
  ].filter(Boolean);
  const live = displayValue(row.value, meta);

  return (
    <div className={cn("flex h-full items-center gap-3 border-b border-border/50 px-3 text-xs", staged !== undefined && "bg-warn/5")}>
      <div className="min-w-0 flex-1" title={meta?.description || meta?.humanName || row.name}>
        <div className="truncate font-mono">{row.name}</div>
        {facts.length > 0 ? <div className="truncate text-muted-foreground">{facts.join(" · ")}</div> : null}
      </div>
      <span className="w-40 truncate text-right font-mono tabular-nums text-muted-foreground max-sm:hidden" title={live}>
        {live}
      </span>
      {meta?.readOnly ? (
        <span className="w-28 text-right text-muted-foreground">{t("telemetry.params.readOnly")}</span>
      ) : meta?.values && meta.values.size > 0 ? (
        <EnumSelect values={meta.values} value={value} onChange={onStage} className="h-8 w-28" />
      ) : meta?.bitmask && meta.bitmask.size > 0 ? (
        <Button size="sm" variant="outline" className="h-8 w-28 justify-start text-xs" onClick={onEditBits}>
          {t("telemetry.params.setBits")}
        </Button>
      ) : (
        <NumberEditor name={row.name} value={value} meta={meta} onCommit={onStage} />
      )}
    </div>
  );
}
