import { useQuery } from "@tanstack/react-query";
import { Cog } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { useNow } from "@/hooks/use-now";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { severityClasses } from "@ados/web-shared/format.ts";
import { serviceStateLabel, serviceStateTone } from "@ados/web-shared/state-labels.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { liveData } from "@ados/web-shared/ui/freshness.ts";

interface ServiceDescriptor {
  name: string;
  state: string;
  sub_state?: string;
  active?: boolean;
  description?: string;
}

interface ServicesResponse {
  services: ServiceDescriptor[];
}

const ADOS_PREFIX = "ados-";
const SERVICES_POLL_MS = 4_000;

export function ServicesPanel() {
  const { t } = useTranslation();
  const q = useQuery<ServicesResponse>({
    queryKey: ["services"],
    queryFn: ({ signal }) =>
      apiFetch<ServicesResponse>("/api/services", { signal }),
    refetchInterval: SERVICES_POLL_MS,
  });
  const now = useNow();
  // Agent down: the last service states are not shown as current.
  const live = liveData(q, SERVICES_POLL_MS, now);
  const services = (live?.services ?? []).filter((s) => s.name.startsWith(ADOS_PREFIX));

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Cog className="h-3.5 w-3.5" />
          {t("panels.services.title")}
        </CardTitle>
      </CardHeader>
      <CardContent>
        {live ? (
          services.length === 0 ? (
            <p className="text-xs text-muted-foreground">
              <Trans
                i18nKey="panels.services.inventoryUnavailable"
                components={{ mono: <span className="font-mono" /> }}
              />
            </p>
          ) : null
        ) : q.isLoading ? (
          <p className="text-xs text-muted-foreground">{t("panels.services.loading")}</p>
        ) : (
          <p className="text-xs text-destructive">{t("panels.services.unavailable")}</p>
        )}
        <ul className="grid gap-x-6 sm:grid-cols-2 xl:grid-cols-4">
          {services.map((s) => {
            const tone = serviceStateTone(s.state);
            const sev = severityClasses(tone);
            return (
              <li key={s.name} className="flex min-w-0 items-center gap-2 border-b border-border/50 py-1.5">
                <span className={cn("h-1.5 w-1.5 shrink-0 rounded-full", sev.dot)} />
                <span className="min-w-0 flex-1 truncate font-mono text-xs" title={s.name}>
                  {s.name.replace(ADOS_PREFIX, "")}
                </span>
                <span className={cn("text-xs", tone === "ok" ? "text-muted-foreground" : sev.text)}>{serviceStateLabel(s.state)}</span>
              </li>
            );
          })}
        </ul>
      </CardContent>
    </Card>
  );
}
