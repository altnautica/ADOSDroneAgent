import { Layers } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  Card,
  CardContent,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { useNow } from "@/hooks/use-now";
import { useResource } from "@/hooks/use-resource";
import { liveData } from "@/lib/freshness";
import { fmtBitrate } from "@ados/web-shared/format.ts";

// GET /api/v1/ground-station/wfb/receiver/combined — the receiver's combined
// FEC output. Every counter is null under `stale: true` (nothing is reporting).
interface ReceiverCombined {
  fragments_after_dedup: number | null;
  fec_repaired: number | null;
  output_kbps: number | null;
  up: boolean | null;
  stale: boolean;
}

// GET /api/v1/ground-station/wfb/receiver/relays — per-relay fragment counts.
// `relays` is null (not []) under `stale: true`.
interface ReceiverRelays {
  relays: { mac: string; last_seen_ms: number; fragments: number }[] | null;
  stale: boolean;
}

const SOURCES_POLL_MS = 2_000;

export function SourcesPanel() {
  const { t } = useTranslation();
  const combined = useResource<ReceiverCombined>(
    "gs-receiver-combined",
    "/api/v1/ground-station/wfb/receiver/combined",
    SOURCES_POLL_MS,
  );
  const relays = useResource<ReceiverRelays>(
    "gs-receiver-relays",
    "/api/v1/ground-station/wfb/receiver/relays",
    SOURCES_POLL_MS,
  );
  // Agent down: the last read is not shown as current.
  const now = useNow(1_000);
  const c = liveData(combined, SOURCES_POLL_MS, now);
  const r = liveData(relays, SOURCES_POLL_MS, now);
  const stale = c?.stale === true;
  const perSource = r?.stale ? null : (r?.relays ?? null);

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Layers className="h-3.5 w-3.5" />
          {t("panels.sources.title")}
          {stale && (
            <span className="ml-auto text-xs px-1.5 py-0.5 rounded border border-warn/40 text-warn">
              {t("panels.sources.stale")}
            </span>
          )}
        </CardTitle>
      </CardHeader>
      <CardContent>
        {combined.isError ? (
          <p className="text-xs text-destructive">{t("panels.sources.readError")}</p>
        ) : (
          <div className="grid grid-cols-2 gap-x-4 gap-y-1.5 text-sm">
            <div className="text-xs text-muted-foreground">{t("panels.sources.combinedOutput")}</div>
            <div className="font-mono">{fmtBitrate(c?.output_kbps)}</div>

            <div className="text-xs text-muted-foreground">{t("panels.sources.fragmentsDedup")}</div>
            <div className="font-mono">{c?.fragments_after_dedup?.toLocaleString() ?? "—"}</div>

            <div className="text-xs text-muted-foreground">{t("panels.sources.fecRepaired")}</div>
            <div className="font-mono">{c?.fec_repaired?.toLocaleString() ?? "—"}</div>

            <div className="text-xs text-muted-foreground">{t("panels.sources.relays")}</div>
            <div className="font-mono">{perSource ? perSource.length : "—"}</div>
          </div>
        )}

        {perSource && perSource.length > 0 && (
          <ul className="pt-3 mt-3 border-t border-border/50 space-y-1 text-xs font-mono">
            {perSource.map((relay) => (
              <li key={relay.mac} className="flex justify-between gap-2 text-muted-foreground">
                <span className="truncate">{relay.mac}</span>
                <span>{t("panels.sources.frags", { frags: relay.fragments.toLocaleString() })}</span>
              </li>
            ))}
          </ul>
        )}
        {perSource && perSource.length === 0 && (
          <p className="text-xs text-muted-foreground pt-3 mt-3 border-t border-border/50">
            {t("panels.sources.noRelayContributing")}
          </p>
        )}
        {!perSource && !relays.isLoading && (
          <p className="text-xs text-muted-foreground pt-3 mt-3 border-t border-border/50">
            {t("panels.sources.notReporting")}
          </p>
        )}
      </CardContent>
    </Card>
  );
}
