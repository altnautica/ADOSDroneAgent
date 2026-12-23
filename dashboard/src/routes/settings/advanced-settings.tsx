import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfigToggle, RestartMark } from "@/components/settings/config-fields";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { SettingHead } from "@/components/settings/setting-head";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useConfig } from "@/hooks/use-config";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { noteSaved } from "@/stores/restart-store";
import { advancedSectionSchema, postApply } from "@ados/web-shared/api/apply-actions.ts";
import { issueMessage } from "@/lib/validation-message";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { LOG_LEVEL_LABEL, LOG_LEVELS, type LogLevel } from "@ados/web-shared/settings/advanced.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

export function AdvancedSettings() {
  const { t } = useTranslation();
  const config = useConfig();

  const initialLevel = (config.data?.logging?.level?.toLowerCase() as LogLevel) ?? "info";
  const initialOverride = config.data?.agent?.board_override ?? "";

  const [logLevel, setLogLevel] = useState<LogLevel>(initialLevel);
  const [boardOverride, setBoardOverride] = useState(initialOverride);

  const [overrideConfirmOpen, setOverrideConfirmOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [validationError, setValidationError] = useState<string | null>(null);

  // Re-seed per value: a refetch after one write must not wipe another draft.
  const read = config.data !== undefined;
  useEffect(() => {
    if (read) setLogLevel(initialLevel);
  }, [read, initialLevel]);
  useEffect(() => {
    if (read) setBoardOverride(initialOverride);
  }, [read, initialOverride]);
  useDirtyGuard(boardOverride !== initialOverride || busy);

  async function applyLogLevel(next: LogLevel) {
    const previous = logLevel;
    setLogLevel(next);
    try {
      const res = await postApply({ advanced: { log_level: next } });
      const section = res.sections.advanced;
      if (!res.overall || !section?.ok) {
        setLogLevel(previous);
        toast.err(section?.message ?? t("settingsMore.advanced.logLevelFailed"));
      } else {
        toast.ok(section.message || t("settingsMore.advanced.logLevelSet", { level: t(LOG_LEVEL_LABEL[next]) }));
        noteSaved("logging.level");
        void config.refetch();
      }
    } catch (err) {
      setLogLevel(previous);
      toastFromError(err, t("settingsMore.advanced.logLevelFailed"));
    }
  }

  async function applyOverride() {
    setBusy(true);
    try {
      const res = await postApply({
        advanced: { board_override: boardOverride },
      });
      const section = res.sections.advanced;
      if (res.overall && section?.ok) {
        toast.ok(section.message || t("settingsMore.advanced.overrideSaved"));
        config.refetch();
      } else {
        toast.err(section?.message ?? t("settingsMore.advanced.applyFailed"));
      }
    } catch (err) {
      toastFromError(err, t("settingsMore.advanced.applyFailed"));
    } finally {
      setBusy(false);
    }
  }

  function validateOverride(): boolean {
    const result = advancedSectionSchema.safeParse({
      board_override: boardOverride,
    });
    if (!result.success) {
      const first = result.error.issues[0];
      setValidationError(issueMessage(first));
      return false;
    }
    setValidationError(null);
    return true;
  }

  if (config.isLoading) {
    return <p className="text-xs text-muted-foreground">{t("settings.shared.readingConfig")}</p>;
  }
  if (config.isError || !config.data) {
    return <ReadErrorCard message={t("settingsMore.advanced.readFailed")} onRetry={() => void config.refetch()} />;
  }

  return (
    <CardGrid>
      <Card id="log-store">
        <CardContent className="pt-4">
          <ConfigToggle
            configKey="logging.store.enabled"
            label={t("settingsMore.advanced.logStoreLabel")}
            hint={t("settingsMore.advanced.logStoreHint")}
            value={(config.data.logging as { store?: { enabled?: boolean } } | undefined)?.store?.enabled}
          />
        </CardContent>
      </Card>

      <Card>
        <CardContent className="pt-4 space-y-3">
          <SettingHead title={t("settingsMore.advanced.logLevel")} help={t("settingsMore.advanced.logLevelHint")} />
          <div className="flex flex-wrap gap-2">
            {LOG_LEVELS.map((lvl) => {
              const active = lvl === logLevel;
              return (
                <button
                  key={lvl}
                  type="button"
                  onClick={() => {
                    if (lvl !== logLevel) applyLogLevel(lvl);
                  }}
                  aria-pressed={active}
                  className={`rounded-md border px-3 py-1 text-xs transition-colors max-md:min-h-11 ${
                    active
                      ? "border-primary bg-primary/15 text-foreground"
                      : "border-border bg-background text-muted-foreground hover:bg-accent/40"
                  }`}
                >
                  {t(LOG_LEVEL_LABEL[lvl])}
                </button>
              );
            })}
          </div>
          <RestartMark configKey="logging.level" />
        </CardContent>
      </Card>

      <Card>
        <CardContent className="pt-4 space-y-3">
          <SettingHead title={t("settingsMore.advanced.boardOverride")} help={t("settingsMore.advanced.boardOverrideHint")} />
          <div className="space-y-2">
            <Label htmlFor="board-override">{t("settingsMore.advanced.slug")}</Label>
            <Input
              id="board-override"
              spellCheck={false}
              autoComplete="off"
              maxLength={64}
              placeholder={t("settingsMore.advanced.autoDetect")}
              value={boardOverride}
              onChange={(e) => {
                setBoardOverride(e.target.value);
                setValidationError(null);
              }}
            />
          </div>

          {validationError && (
            <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
              {validationError}
            </div>
          )}

          <div className="flex justify-end">
            <Button
              variant="default"
              disabled={boardOverride === initialOverride || busy}
              onClick={() => {
                if (validateOverride()) setOverrideConfirmOpen(true);
              }}
            >
              {t("settingsMore.advanced.saveOverride")}
            </Button>
          </div>
        </CardContent>
      </Card>

      <ConfirmDialog
        open={overrideConfirmOpen}
        onOpenChange={setOverrideConfirmOpen}
        title={t("settingsMore.advanced.confirmTitle")}
        description={
          <Trans
            i18nKey="settingsMore.advanced.confirmBody"
            values={{ slug: boardOverride || t("settingsMore.advanced.autoDetect") }}
            components={{ slug: <span className="font-mono font-medium" /> }}
          />
        }
        confirmLabel={t("settingsMore.advanced.applyOverride")}
        destructive
        onConfirm={applyOverride}
      />
    </CardGrid>
  );
}
