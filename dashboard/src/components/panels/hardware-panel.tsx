// Hardware panel for the home page. Wraps HardwareItemList with a
// header (last_run timestamp + Rescan button) and a stale-data
// indicator. Reads from /api/v1/setup/status which already polls on
// the global cadence; Rescan triggers /hardware-check/refresh and
// invalidates both the setup-status and dashboard-snapshot queries
// so the panel updates immediately.

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Cpu, RefreshCw } from "lucide-react";
import { useTranslation } from "react-i18next";

import { HardwareItemList } from "@/components/panels/hardware-item-list";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useNow } from "@/hooks/use-now";
import { useStatus } from "@/hooks/use-status";
import { refreshHardwareCheck } from "@ados/web-shared/api/setup-actions.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { fmtRelativeTime } from "@ados/web-shared/format.ts";
import { hardwareView, readNotice } from "@ados/web-shared/home-cards.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { cn } from "@ados/web-shared/ui/cn.ts";

export function HardwarePanel() {
  const { t } = useTranslation();
  const status = useStatus();
  const qc = useQueryClient();
  const now = useNow();
  const { items, lastRunMs, stale } = hardwareView(status.data?.hardware_check, now);
  const notice = readNotice(status.data !== undefined, status.isError);

  const refresh = useMutation({
    mutationFn: refreshHardwareCheck,
    onSuccess: () => {
      toast.ok(t("panels.hardware.rescanned"));
      qc.invalidateQueries({ queryKey: ["setup-status"] });
      qc.invalidateQueries({ queryKey: ["dashboard-snapshot"] });
    },
    onError: (err) => toastFromError(err, t("panels.hardware.rescanFailed")),
  });

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Cpu className="h-3.5 w-3.5" />
          {t("panels.hardware.title")}
          {stale || (status.isError && !notice) ? (
            <Badge variant="warning" className="ml-auto">
              {t("cockpit.stale")}
            </Badge>
          ) : lastRunMs !== null ? (
            <span className="ml-auto font-mono text-xs font-normal text-muted-foreground">{fmtRelativeTime(lastRunMs)}</span>
          ) : null}
        </CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        <div className="flex-1">
          {notice === "failed" ? (
            <p className="text-sm text-destructive">{t("cockpit.readFailed.hardware")}</p>
          ) : notice === "loading" ? (
            <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
          ) : items.length > 0 ? (
            <HardwareItemList items={items} />
          ) : (
            <p className="text-sm text-muted-foreground">
              {lastRunMs === null ? t("panels.hardware.scanning") : t("panels.hardwareList.empty")}
            </p>
          )}
        </div>
        <div className="flex justify-end">
          <Button variant="outline" size="sm" disabled={refresh.isPending} onClick={() => refresh.mutate()}>
            <RefreshCw className={cn("h-3.5 w-3.5", refresh.isPending && "animate-spin")} />
            {t("panels.hardware.rescan")}
          </Button>
        </div>
      </CardContent>
    </Card>
  );
}
