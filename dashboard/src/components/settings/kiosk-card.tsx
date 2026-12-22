// The HDMI kiosk: on or off, and its output mode. The running kiosk watches
// its config and applies either change itself.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Monitor } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfirmSwitch } from "@/components/settings/confirm-switch";
import { getDisplay, KIOSK_RESOLUTIONS, putDisplay, type DisplayUpdate, type KioskResolution } from "@ados/web-shared/api/ground-io.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

const DISPLAY_KEY = ["io-display"] as const;
const DISPLAY_POLL_MS = 10_000;

export function KioskCard() {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const display = useQuery({
    queryKey: DISPLAY_KEY,
    queryFn: ({ signal }) => getDisplay(signal),
    refetchInterval: DISPLAY_POLL_MS,
  });
  const [busy, setBusy] = useState(false);
  const d = display.data;

  async function write(update: DisplayUpdate) {
    setBusy(true);
    try {
      qc.setQueryData(DISPLAY_KEY, await putDisplay(update));
      toast.ok(t("settings.shared.saved"));
    } catch (err) {
      toastFromError(err, t("settings.shared.saveFailed"));
      throw err;
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Monitor className="h-3.5 w-3.5" />
          {t("io.display.title")}
        </CardTitle>
      </CardHeader>
      <CardContent>
        {display.isError ? (
          <ReadErrorCard message={t("io.display.readFailed")} onRetry={() => void display.refetch()} />
        ) : !d ? (
          <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
        ) : (
          <>
            <StatRow
              className="items-center"
              label={t("io.display.kiosk")}
              value={
                <ConfirmSwitch
                  checked={d.kioskEnabled}
                  disabled={busy}
                  label={t("io.display.kiosk")}
                  on={{ title: t("io.display.onTitle"), body: t("io.display.onBody") }}
                  off={{ title: t("io.display.offTitle"), body: t("io.display.offBody") }}
                  onChange={(next) => write({ kiosk_enabled: next })}
                />
              }
            />
            <StatRow
              className="items-center"
              label={<label htmlFor="kiosk-resolution">{t("io.display.resolution")}</label>}
              value={
                <select
                  id="kiosk-resolution"
                  className="h-8 rounded-md border border-input bg-background px-2 text-sm max-md:h-11"
                  value={d.resolution ?? "auto"}
                  disabled={busy}
                  onChange={(e) => void write({ resolution: e.target.value as KioskResolution }).catch(() => undefined)}
                >
                  {KIOSK_RESOLUTIONS.map((r) => (
                    <option key={r} value={r}>
                      {r === "auto" ? t("io.display.auto") : r}
                    </option>
                  ))}
                </select>
              }
            />
            <StatRow label={t("io.display.target")} value={d.kioskTargetUrl ?? t("io.display.default")} />
          </>
        )}
      </CardContent>
    </Card>
  );
}
