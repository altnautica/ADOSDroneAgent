// The hardware check on the System screen: every probed item from the setup
// status (required first), its state word and the fix hint for anything not
// ok, plus a Rescan (`POST /api/v1/setup/hardware-check/refresh`, residual
// Python; a 501 is reported as a toast, not hidden).

import { useState } from "react";
import { RefreshCw } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ActionButton } from "@/components/ui/data";
import type { HardwareCheckItem, SetupStatus } from "@ados/web-shared/agent-api.generated.ts";
import { refreshHardwareCheck } from "@ados/web-shared/api/setup-actions.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { fmtRelativeTime } from "@ados/web-shared/format.ts";
import { HARDWARE_TONE, hardwareView, readNotice } from "@ados/web-shared/home-cards.ts";
import "@ados/web-shared/i18n.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

import { SystemCard } from "./system-card";

export function HardwareCard({
  setup,
  failed,
  nowMs,
  onRescanned,
}: {
  /** The last setup status received. */
  setup: SetupStatus | null;
  /** The most recent read failed. */
  failed: boolean;
  nowMs: number;
  /** Re-reads the setup status after a rescan. */
  onRescanned: () => void;
}) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const { items, lastRunMs, stale } = hardwareView(setup?.hardware_check, nowMs);
  const notice = readNotice(setup != null, failed);

  const rescan = () => {
    if (busy) return;
    setBusy(true);
    refreshHardwareCheck()
      .then(() => toast.ok(t("panels.hardware.rescanned")))
      .catch((err: unknown) => toastFromError(err, t("panels.hardware.rescanFailed")))
      .finally(() => {
        setBusy(false);
        onRescanned();
      });
  };

  /** What the item says under its name: how to fix it, else its detail. */
  const hint = (item: HardwareCheckItem) => {
    if (item.state !== "ok" && item.fix_hint) return `${t("panels.hardwareList.fix")} ${item.fix_hint}`;
    return item.detail || (item.required ? t("panels.hardwareList.required") : t("panels.hardwareList.optional"));
  };

  return (
    <SystemCard
      title={t("panels.hardware.title")}
      trailing={
        stale || (failed && !notice) ? (
          <span className="text-xs font-normal text-warn">{t("cockpit.stale")}</span>
        ) : lastRunMs !== null ? (
          <span className="font-mono text-xs font-normal text-muted-foreground">{fmtRelativeTime(lastRunMs)}</span>
        ) : null
      }
    >
      {notice === "failed" ? (
        <p className="text-xs text-err">{t("cockpit.readFailed.hardware")}</p>
      ) : notice === "loading" ? (
        <p className="text-xs text-muted-foreground">{t("common.loading")}</p>
      ) : items.length === 0 ? (
        <p className="text-xs text-muted-foreground">
          {lastRunMs === null ? t("panels.hardware.scanning") : t("panels.hardwareList.empty")}
        </p>
      ) : (
        items.map((item) => (
          <StatRow
            key={item.id}
            label={<span className="text-sm text-foreground">{item.label}</span>}
            hint={hint(item)}
            value={t(`panels.hardwareList.state.${item.state}`)}
            tone={HARDWARE_TONE[item.state]}
            mono={false}
          />
        ))
      )}
      <div className="pt-[0.6rem]">
        <ActionButton label={t("panels.hardware.rescan")} icon={RefreshCw} onClick={rescan} busy={busy} full />
      </div>
    </SystemCard>
  );
}
