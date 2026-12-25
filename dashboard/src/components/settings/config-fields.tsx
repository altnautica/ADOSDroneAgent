// Reusable config-backed form controls for the curated settings pages.
//
// Every write goes through PUT /api/config (putConfigChecked), which surfaces
// the agent's soft-error bodies (unknown key, bad value, failed disk write) as
// real failures. On success the control refetches the config query so the
// rendered value is the read-back, not the optimistic guess; on failure it
// rolls back to the previous value. Unknown reads unknown — a control seeds its
// draft from the live value and shows nothing it did not read.
//
// What a key needs besides its value comes from the key itself: the question
// asked before a risky write (`askFirst`) and the mark naming the service that
// has to restart before the change applies (`restartNote`).

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { RadioCardGroup } from "@/components/ui/radio-card-group";
import { Switch } from "@/components/ui/switch";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { SettingHead } from "@/components/settings/setting-head";
import { toggleView } from "@/lib/config-toggle";
import { useConfig } from "@/hooks/use-config";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { noteSaved } from "@/stores/restart-store";
import { putConfigChecked } from "@ados/web-shared/api/apply-actions.ts";
import { numberBound, useConfigSchema } from "@ados/web-shared/config-schema.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { askFirst, type Question } from "@ados/web-shared/settings/ask-first.ts";
import { restartNote } from "@ados/web-shared/settings/restart.ts";

/** Under a setting: which restart applies a change to it. */
export function RestartMark({ configKey }: { configKey: string }) {
  const { schema } = useConfigSchema();
  const note = restartNote(schema, configKey);
  return note ? <p className="text-xs text-muted-foreground">{note}</p> : null;
}

/** Hold a write until the operator answers its question; one with no question
 *  runs at once. `run` throws to keep the dialog open. */
function useAskedWrite<T extends string | number | boolean>(configKey: string, run: (next: T) => Promise<void>) {
  const [asking, setAsking] = useState<{ next: T; question: Question } | null>(null);
  return {
    request: (next: T) => {
      const question = askFirst(configKey, next);
      if (question) setAsking({ next, question });
      else void run(next).catch(() => undefined);
    },
    dialog: (
      <ConfirmDialog
        open={asking !== null}
        onOpenChange={(open) => {
          if (!open) setAsking(null);
        }}
        title={asking?.question.title ?? ""}
        description={asking?.question.body ?? ""}
        confirmLabel={asking?.question.action}
        onConfirm={() => (asking ? run(asking.next) : undefined)}
      />
    ),
  };
}

/** A boolean config key rendered as a switch. Optimistic with rollback. */
export function ConfigToggle({
  configKey,
  label,
  hint,
  value,
  disabled = false,
  onCommitted,
}: {
  configKey: string;
  label: string;
  hint?: string;
  value: boolean | undefined;
  disabled?: boolean;
  onCommitted?: (next: boolean) => void;
}) {
  const { t } = useTranslation();
  const config = useConfig();
  // `checked` holds the optimistic value; undefined until the key is read.
  const [checked, setChecked] = useState(value);
  const [writing, setWriting] = useState(false);

  useEffect(() => {
    setChecked(value);
  }, [value]);

  const view = toggleView(checked, writing, disabled);
  const write = useAskedWrite<boolean>(configKey, async (next) => {
    const previous = checked;
    setChecked(next);
    setWriting(true);
    try {
      await putConfigChecked(configKey, String(next));
      toast.ok(t("settings.shared.saved"));
      noteSaved(configKey);
      void config.refetch();
      onCommitted?.(next);
    } catch (err) {
      setChecked(previous);
      toastFromError(err, t("settings.shared.saveFailed"));
      throw err;
    } finally {
      setWriting(false);
    }
  });

  return (
    <div className="flex min-h-9 items-center justify-between gap-4 max-md:min-h-11">
      <div className="min-w-0 space-y-0.5">
        <SettingHead title={label} help={hint} />
        <RestartMark configKey={configKey} />
      </div>
      <div className="flex shrink-0 items-center gap-2">
        {view.unknown ? <span className="text-xs text-muted-foreground">{t("common.dash")}</span> : null}
        <Switch checked={view.checked} onCheckedChange={write.request} disabled={view.disabled} aria-label={label} />
      </div>
      {write.dialog}
    </div>
  );
}

/** The tighter of a schema bound and a narrowing one (`pick` is Math.max for
 *  a floor, Math.min for a ceiling). */
function tighter(a: number | undefined, b: number | undefined, pick: (x: number, y: number) => number) {
  if (a === undefined) return b;
  return b === undefined ? a : pick(a, b);
}

/** A numeric config key with a dirty-tracked Save button. Its bounds and
 * integer rule come from the config schema at `configKey`; `min`/`max` only
 * narrow them (a cross-field rule such as critical below low). Keeps the
 * draft on failure so the operator can retry. `check` adds a cross-field rule
 * (its message blocks Save). */
export function ConfigNumberField({
  configKey,
  id,
  label,
  hint,
  value,
  integer: integerHint = true,
  min: narrowMin,
  max: narrowMax,
  disabled = false,
  check,
}: {
  configKey: string;
  id: string;
  label: string;
  hint?: string;
  value: number | undefined;
  /** Whole numbers only, for a key the schema does not describe. */
  integer?: boolean;
  min?: number;
  max?: number;
  disabled?: boolean;
  check?: (n: number) => string | null;
}) {
  const { t } = useTranslation();
  const config = useConfig();
  const { schema } = useConfigSchema();
  const bound = numberBound(schema, configKey);
  const integer = bound ? bound.int : integerHint;
  const min = tighter(bound?.min, narrowMin, Math.max);
  const max = tighter(bound?.max, narrowMax, Math.min);
  const current = value === undefined ? "" : String(value);
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const shown = draft ?? current;
  const dirty = draft !== null && draft !== current;
  useDirtyGuard(dirty || saving);

  function validate(raw: string): string | null {
    const trimmed = raw.trim();
    if (trimmed.length === 0) return t("settings.shared.enterValue");
    const n = Number(trimmed);
    if (!Number.isFinite(n)) return t("settings.shared.enterNumber");
    if (integer && !Number.isInteger(n)) return t("settings.shared.enterWholeNumber");
    if (min !== undefined && n < min) return t("settings.shared.mustBeAtLeast", { min });
    if (max !== undefined && n > max) return t("settings.shared.mustBeAtMost", { max });
    return check ? check(n) : null;
  }

  const error = dirty ? validate(shown) : null;
  // A number, not the text: an optional key that is still null has no live
  // type for the agent to coerce a string to.
  const write = useAskedWrite<number>(configKey, async (next) => {
    setSaving(true);
    try {
      await putConfigChecked(configKey, next);
      toast.ok(t("settings.shared.saved"));
      noteSaved(configKey);
      void config.refetch();
      setDraft(null);
    } catch (err) {
      toastFromError(err, t("settings.shared.saveFailed"));
      throw err;
    } finally {
      setSaving(false);
    }
  });

  return (
    <div className="space-y-1.5">
      <SettingHead title={label} help={hint} htmlFor={id} />
      <div className="flex items-center gap-3">
        <Input
          id={id}
          inputMode="numeric"
          value={shown}
          onChange={(e) => setDraft(e.target.value)}
          disabled={disabled || saving}
          aria-invalid={error !== null}
          className="font-mono max-w-[10rem]"
        />
        <Button
          variant="default"
          disabled={disabled || saving || !dirty || error !== null}
          onClick={() => write.request(Number(shown.trim()))}
        >
          {saving ? t("settings.shared.saving") : t("settings.shared.save")}
        </Button>
      </div>
      {error && <p className="text-xs text-destructive">{error}</p>}
      <RestartMark configKey={configKey} />
      {write.dialog}
    </div>
  );
}

/** A text config key with a dirty-tracked Save button. */
export function ConfigTextField({
  configKey,
  id,
  label,
  hint,
  value,
  placeholder,
  disabled = false,
  required = false,
}: {
  configKey: string;
  id: string;
  label: string;
  hint?: string;
  value: string | undefined;
  placeholder?: string;
  disabled?: boolean;
  /** An empty value is refused. */
  required?: boolean;
}) {
  const { t } = useTranslation();
  const config = useConfig();
  const current = value ?? "";
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const shown = draft ?? current;
  const dirty = draft !== null && draft !== current;
  useDirtyGuard(dirty || saving);

  async function save() {
    if (!dirty || saving) return;
    setSaving(true);
    try {
      await putConfigChecked(configKey, shown.trim());
      toast.ok(t("settings.shared.saved"));
      noteSaved(configKey);
      void config.refetch();
      setDraft(null);
    } catch (err) {
      toastFromError(err, t("settings.shared.saveFailed"));
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="space-y-1.5">
      <SettingHead title={label} help={hint} htmlFor={id} />
      <div className="flex items-center gap-3">
        <Input
          id={id}
          value={shown}
          placeholder={placeholder}
          onChange={(e) => setDraft(e.target.value)}
          disabled={disabled || saving}
          className="font-mono"
        />
        <Button
          variant="default"
          disabled={disabled || saving || !dirty || (required && shown.trim() === "")}
          onClick={() => void save()}
        >
          {saving ? t("settings.shared.saving") : t("settings.shared.save")}
        </Button>
      </div>
      <RestartMark configKey={configKey} />
    </div>
  );
}

/** An enum config key as a drop-down. Writes on selection, with rollback on
 *  failure. A stored value outside the options is listed as it is. */
export function ConfigSelectField({
  configKey,
  id,
  label,
  hint,
  value,
  options,
  write: ownWrite,
}: {
  configKey: string;
  id: string;
  label: string;
  hint?: string;
  value: string | undefined;
  options: ReadonlyArray<{ value: string; label: string }>;
  /** Replaces the plain write of `configKey`. Answers whether it stored
   *  anything; false is a choice with nothing to store yet. */
  write?: (next: string) => Promise<boolean>;
}) {
  const { t } = useTranslation();
  const config = useConfig();
  // The value being written; null shows the stored one.
  const [pending, setPending] = useState<string | null>(null);
  const shown = pending ?? value ?? "";

  const write = useAskedWrite<string>(configKey, async (next) => {
    setPending(next);
    try {
      if (ownWrite) {
        if (!(await ownWrite(next))) return;
      } else {
        await putConfigChecked(configKey, next);
      }
      toast.ok(t("settings.shared.saved"));
      noteSaved(configKey);
    } catch (err) {
      toastFromError(err, t("settings.shared.saveFailed"));
      throw err;
    } finally {
      await config.refetch();
      setPending(null);
    }
  });

  return (
    <div className="space-y-1.5">
      <SettingHead title={label} help={hint} htmlFor={id} />
      <select
        id={id}
        value={shown}
        disabled={pending !== null}
        onChange={(e) => write.request(e.target.value)}
        className="h-9 w-full rounded-md border border-input bg-background px-2 text-sm disabled:opacity-50 max-md:h-11"
      >
        {options.some((o) => o.value === shown) ? null : (
          <option value={shown} disabled>
            {shown === "" ? t("settings.shared.unknown") : shown}
          </option>
        )}
        {options.map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </select>
      <RestartMark configKey={configKey} />
      {write.dialog}
    </div>
  );
}

/** An enum config key rendered as a radio-card group. Writes on selection,
 * with rollback on failure. */
export function ConfigEnumField<T extends string>({
  configKey,
  value,
  options,
  columns = 2,
  disabled = false,
}: {
  configKey: string;
  value: T | undefined;
  options: ReadonlyArray<{ value: T; label: string; description?: string; disabled?: boolean }>;
  columns?: 1 | 2 | 3;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const config = useConfig();
  const [selected, setSelected] = useState<T | null>(value ?? null);

  useEffect(() => {
    setSelected(value ?? null);
  }, [value]);

  const write = useAskedWrite<T>(configKey, async (next) => {
    const previous = selected;
    setSelected(next);
    try {
      await putConfigChecked(configKey, next);
      toast.ok(t("settings.shared.saved"));
      noteSaved(configKey);
      void config.refetch();
    } catch (err) {
      setSelected(previous);
      toastFromError(err, t("settings.shared.saveFailed"));
      throw err;
    }
  });

  return (
    <div className="space-y-2">
      <RadioCardGroup
        value={selected}
        onChange={(v) => {
          if (v !== selected && !disabled) write.request(v);
        }}
        options={options}
        columns={columns}
      />
      <RestartMark configKey={configKey} />
      {write.dialog}
    </div>
  );
}
