// Reusable config-backed form controls for the curated settings pages.
//
// Every write goes through PUT /api/config (putConfigChecked), which surfaces
// the agent's soft-error bodies (unknown key, bad value, failed disk write) as
// real failures. On success the control refetches the config query so the
// rendered value is the read-back, not the optimistic guess; on failure it
// rolls back to the previous value. Unknown reads unknown — a control seeds its
// draft from the live value and shows nothing it did not read.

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
import { putConfigChecked } from "@ados/web-shared/api/apply-actions.ts";
import { numberBound, useConfigSchema } from "@ados/web-shared/config-schema.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";

/** A boolean config key rendered as a switch. Optimistic with rollback. */
export function ConfigToggle({
  configKey,
  label,
  hint,
  value,
  disabled = false,
  onCommitted,
  confirm,
}: {
  configKey: string;
  label: string;
  hint?: string;
  value: boolean | undefined;
  disabled?: boolean;
  onCommitted?: (next: boolean) => void;
  /** The question to ask before writing `next`, or null to write at once. */
  confirm?: (next: boolean) => { title: string; description: string } | null;
}) {
  const { t } = useTranslation();
  const config = useConfig();
  // `checked` holds the optimistic value; undefined until the key is read.
  const [checked, setChecked] = useState(value);
  const [writing, setWriting] = useState(false);
  const [asking, setAsking] = useState<{ next: boolean; title: string; description: string } | null>(null);

  useEffect(() => {
    setChecked(value);
  }, [value]);

  const view = toggleView(checked, writing, disabled);

  async function apply(next: boolean) {
    const previous = checked;
    setChecked(next);
    setWriting(true);
    try {
      await putConfigChecked(configKey, String(next));
      toast.ok(t("settings.shared.saved"));
      config.refetch();
      onCommitted?.(next);
    } catch (err) {
      setChecked(previous);
      toastFromError(err, t("settings.shared.saveFailed"));
    } finally {
      setWriting(false);
    }
  }

  return (
    <div className="flex min-h-9 items-center justify-between gap-4 max-md:min-h-11">
      <SettingHead title={label} help={hint} />
      <div className="flex shrink-0 items-center gap-2">
        {view.unknown ? <span className="text-xs text-muted-foreground">{t("common.dash")}</span> : null}
        <Switch
          checked={view.checked}
          onCheckedChange={(v) => {
            const q = confirm?.(v) ?? null;
            if (q) setAsking({ next: v, ...q });
            else void apply(v);
          }}
          disabled={view.disabled}
          aria-label={label}
        />
      </div>
      {confirm ? (
        <ConfirmDialog
          open={asking !== null}
          onOpenChange={(open) => {
            if (!open) setAsking(null);
          }}
          title={asking?.title ?? ""}
          description={asking?.description ?? ""}
          onConfirm={() => (asking ? apply(asking.next) : undefined)}
        />
      ) : null}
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
 * (its message blocks Save); with `confirm`, Save waits for a yes. */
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
  confirm,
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
  confirm?: { title: string; description: string; confirmLabel?: string };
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
  const [asking, setAsking] = useState(false);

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

  async function save() {
    if (!dirty || error || saving) return;
    setSaving(true);
    try {
      // A number, not the text: an optional key that is still null has no
      // live type for the agent to coerce a string to.
      await putConfigChecked(configKey, Number(shown.trim()));
      toast.ok(t("settings.shared.saved"));
      config.refetch();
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
          inputMode="numeric"
          value={shown}
          onChange={(e) => setDraft(e.target.value)}
          disabled={disabled || saving}
          className="font-mono max-w-[10rem]"
        />
        <Button
          variant="default"
          disabled={disabled || saving || !dirty || error !== null}
          onClick={() => (confirm ? setAsking(true) : void save())}
        >
          {saving ? t("settings.shared.saving") : t("settings.shared.save")}
        </Button>
      </div>
      {error && <p className="text-xs text-destructive">{error}</p>}
      {confirm ? (
        <ConfirmDialog
          open={asking}
          onOpenChange={setAsking}
          title={confirm.title}
          description={confirm.description}
          confirmLabel={confirm.confirmLabel}
          destructive
          onConfirm={save}
        />
      ) : null}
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
      config.refetch();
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
    </div>
  );
}

/** An enum config key as a drop-down. Writes on selection, with rollback on
 *  failure; with `confirm`, a selection waits for a yes. A stored value outside
 *  the options is listed as it is. */
export function ConfigSelectField({
  configKey,
  id,
  label,
  hint,
  value,
  options,
  write,
  confirm,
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
  confirm?: { title: string; description: string; confirmLabel?: string };
}) {
  const { t } = useTranslation();
  const config = useConfig();
  // The value being written; null shows the stored one.
  const [pending, setPending] = useState<string | null>(null);
  const [asking, setAsking] = useState<string | null>(null);
  const shown = pending ?? value ?? "";

  async function apply(next: string) {
    setPending(next);
    try {
      if (write) {
        if (!(await write(next))) return;
      } else {
        await putConfigChecked(configKey, next);
      }
      toast.ok(t("settings.shared.saved"));
    } catch (err) {
      toastFromError(err, t("settings.shared.saveFailed"));
    } finally {
      await config.refetch();
      setPending(null);
    }
  }

  return (
    <div className="space-y-1.5">
      <SettingHead title={label} help={hint} htmlFor={id} />
      <select
        id={id}
        value={shown}
        disabled={pending !== null}
        onChange={(e) => (confirm ? setAsking(e.target.value) : void apply(e.target.value))}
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
      {confirm ? (
        <ConfirmDialog
          open={asking !== null}
          onOpenChange={(open) => {
            if (!open) setAsking(null);
          }}
          title={confirm.title}
          description={confirm.description}
          confirmLabel={confirm.confirmLabel}
          onConfirm={() => (asking === null ? undefined : apply(asking))}
        />
      ) : null}
    </div>
  );
}

/** An enum config key rendered as a radio-card group. Writes on selection,
 * with rollback on failure; with `confirm`, a selection waits for a yes. */
export function ConfigEnumField<T extends string>({
  configKey,
  value,
  options,
  columns = 2,
  disabled = false,
  confirm,
}: {
  configKey: string;
  value: T | undefined;
  options: ReadonlyArray<{ value: T; label: string; description?: string }>;
  columns?: 1 | 2 | 3;
  disabled?: boolean;
  confirm?: (next: T) => { title: string; description: string };
}) {
  const { t } = useTranslation();
  const config = useConfig();
  const [selected, setSelected] = useState<T | null>(value ?? null);
  const [asking, setAsking] = useState<T | null>(null);

  useEffect(() => {
    setSelected(value ?? null);
  }, [value]);

  async function apply(next: T) {
    if (disabled) return;
    const previous = selected;
    setSelected(next);
    try {
      await putConfigChecked(configKey, next);
      toast.ok(t("settings.shared.saved"));
      config.refetch();
    } catch (err) {
      setSelected(previous);
      toastFromError(err, t("settings.shared.saveFailed"));
      throw err;
    }
  }

  const words = asking !== null && confirm ? confirm(asking) : null;
  return (
    <>
      <RadioCardGroup
        value={selected}
        onChange={(v) => {
          if (v === selected) return;
          if (confirm) setAsking(v);
          else void apply(v).catch(() => undefined);
        }}
        options={options}
        columns={columns}
      />
      {confirm && (
        <ConfirmDialog
          open={asking !== null}
          onOpenChange={(open) => {
            if (!open) setAsking(null);
          }}
          title={words?.title ?? ""}
          description={words?.description ?? ""}
          onConfirm={async () => {
            if (asking !== null) await apply(asking);
          }}
        />
      )}
    </>
  );
}
