import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { ConfirmSwitch } from "@/components/settings/confirm-switch";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { getModemStatus, getModemView, setModem } from "@ados/web-shared/api/modem.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import {
  CELLULAR_POLL_MS,
  capMbToGb,
  changeFailedKey,
  changeSavedKey,
  modemFacts,
  parseCapGb,
  presenceKey,
  type CellularChange,
} from "@ados/web-shared/settings/cellular.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { HelpTip } from "@ados/web-shared/ui/help-tip.tsx";
import { Meter } from "@ados/web-shared/ui/meter.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

// Example APN value, not copy.
const APN_PLACEHOLDER = "internet";
const MODEM_KEY = ["gs-modem"] as const;

/** A dirty-tracked text field with a Save button that applies through an async
 * writer and keeps the draft on failure so the operator can retry. */
function ApplyField({
  id,
  label,
  hint,
  placeholder,
  current,
  validate,
  confirm,
  onApply,
}: {
  id: string;
  label: string;
  hint: string;
  placeholder?: string;
  current: string;
  validate?: (draft: string) => string | null;
  /** When set, Save asks first. */
  confirm?: { title: string; body: string };
  onApply: (value: string) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [asking, setAsking] = useState(false);

  const value = draft ?? current;
  const dirty = draft !== null && draft !== current;
  useDirtyGuard(dirty || saving);
  const error = dirty && validate ? validate(value) : null;

  async function apply() {
    if (saving || !dirty || error) return;
    setSaving(true);
    try {
      await onApply(value.trim());
      setDraft(null);
    } catch {
      // onApply surfaced the failure (toast); keep the draft for a retry.
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="space-y-1.5">
      <div className="flex items-center gap-1.5">
        <Label htmlFor={id}>{label}</Label>
        <HelpTip label={t("common.about", { topic: label })}>{hint}</HelpTip>
      </div>
      <div className="flex items-center gap-3">
        <Input
          id={id}
          value={value}
          placeholder={placeholder}
          onChange={(e) => setDraft(e.target.value)}
          disabled={saving}
          className="font-mono"
        />
        <Button
          variant="default"
          disabled={saving || !dirty || error !== null}
          onClick={() => (confirm ? setAsking(true) : void apply())}
        >
          {saving ? t("settings.shared.saving") : t("settings.shared.save")}
        </Button>
      </div>
      {error && <p className="text-xs text-destructive">{error}</p>}
      {confirm && (
        <ConfirmDialog
          open={asking}
          onOpenChange={setAsking}
          title={confirm.title}
          description={confirm.body}
          onConfirm={apply}
        />
      )}
    </div>
  );
}

/** The ground station's live modem: presence, facts and usage, and the writes
 *  whose answer is the read-back. No other profile runs a modem manager, so
 *  the page is a ground-station page only. */
export function CellularSettings() {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const view = useQuery({ queryKey: MODEM_KEY, queryFn: getModemView, refetchInterval: CELLULAR_POLL_MS });
  const presence = useQuery({ queryKey: ["gs-modem-status"], queryFn: getModemStatus, refetchInterval: CELLULAR_POLL_MS });
  const loadFailed = view.isError;
  const modem = view.data;

  async function write(change: CellularChange) {
    try {
      // The agent answers with the modem view over the freshly-persisted
      // config, so the response is the read-back.
      qc.setQueryData(MODEM_KEY, await setModem(change));
      toast.ok(t(changeSavedKey(change)));
    } catch (err) {
      toastFromError(err, t(changeFailedKey(change)));
      throw err;
    }
  }

  if (!modem) {
    return loadFailed ? (
      <ReadErrorCard message={t("settings.cellular.readFailed")} onRetry={() => void view.refetch()} />
    ) : (
      <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
    );
  }

  const facts = modemFacts(modem);
  const capped = facts.capMb !== null && facts.capMb > 0;

  return (
    <CardGrid>
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            {t("settings.cellular.modemTitle")}
            {loadFailed && modem && <Badge variant="warning">{t("cockpit.stale")}</Badge>}
          </CardTitle>
        </CardHeader>
        <CardContent className={loadFailed ? "opacity-50" : undefined}>
          <StatRow label={t("settings.cellular.presence")} value={t(presenceKey(presence.isError ? null : (presence.data ?? null)))} mono={false} />
          <StatRow label={t("settings.cellular.state")} value={facts.state ?? t("settings.shared.unknown")} mono={false} />
          {facts.operator && <StatRow label={t("settings.cellular.operator")} value={facts.operator} />}
          {facts.technology && <StatRow label={t("settings.cellular.technology")} value={facts.technology} />}
          {facts.signalQuality !== null && <StatRow label={t("settings.cellular.signal")} value={`${facts.signalQuality}%`} />}
          {facts.ip && <StatRow label={t("settings.cellular.ip")} value={facts.ip} />}
          <Meter
            className="pt-2"
            label={t("settings.cellular.dataUsed")}
            ariaLabel={t("settings.cellular.dataUsed")}
            value={capped ? facts.usedMb : null}
            max={facts.capMb ?? undefined}
            display={capped ? `${facts.usedMb ?? 0} / ${facts.capMb} MB` : t("settings.cellular.noCap")}
          />
        </CardContent>
      </Card>

      <Card>
        <CardContent className="space-y-5 pt-4">
          <div className="flex items-center justify-between gap-4">
            <div className="flex items-center gap-1.5">
              <span className="text-sm font-medium">{t("settings.cellular.uplinkTitle")}</span>
              <HelpTip label={t("common.about", { topic: t("settings.cellular.uplinkTitle") })}>
                {t("settings.cellular.uplinkHintGs")}
              </HelpTip>
            </div>
            <ConfirmSwitch
              checked={modem.enabled === true}
              label={t("settings.cellular.uplinkTitle")}
              on={{ title: t("settings.cellular.enableTitle"), body: t("settings.cellular.enableBody") }}
              off={{ title: t("settings.cellular.disableTitle"), body: t("settings.cellular.disableBody") }}
              onChange={(enabled) => write({ enabled })}
            />
          </div>

          <ApplyField
            id="cellular-apn"
            label={t("settings.cellular.apn")}
            hint={t("settings.cellular.apnHintExample")}
            placeholder={APN_PLACEHOLDER}
            current={typeof modem.apn === "string" ? modem.apn : ""}
            confirm={{ title: t("settings.cellular.apnConfirmTitle"), body: t("settings.cellular.apnConfirmBody") }}
            onApply={(apn) => write({ apn })}
          />

          <ApplyField
            id="cellular-cap"
            label={t("settings.cellular.capLabel")}
            hint={t("settings.cellular.capHint")}
            placeholder="0"
            current={capMbToGb(facts.capMb)}
            validate={(v) => (parseCapGb(v) === null ? t("settings.cellular.capInvalid") : null)}
            onApply={async (raw) => {
              const gb = parseCapGb(raw);
              if (gb !== null) await write({ cap_gb: gb });
            }}
          />
        </CardContent>
      </Card>
    </CardGrid>
  );
}
