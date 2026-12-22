// The radio's transmit power, bounded by the ceiling the radio reports for its
// region. The write is held back while the vehicle is armed or its arm state
// is not known, as the agent holds it.

import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { useNow } from "@/hooks/use-now";
import { SNAPSHOT_POLL_MS, useSnapshot } from "@/hooks/use-snapshot";
import { useWfb, WFB_POLL_MS } from "@/hooks/use-wfb";
import { armedRefusalText, radioWriteBlock } from "@ados/web-shared/api/radio-gate.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { txPowerBlock, txPowerBounds } from "@ados/web-shared/api/tx-power.ts";
import { setWfbTxPower } from "@ados/web-shared/api/wfb.ts";
import { DASH } from "@ados/web-shared/format.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

export function TxPowerCard() {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const now = useNow();
  const wfb = useWfb();
  const w = liveData(wfb, WFB_POLL_MS, now);
  const fc = liveData(useSnapshot(), SNAPSHOT_POLL_MS, now)?.fc;
  const [draft, setDraft] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);

  const bounds = txPowerBounds(w);
  const current = typeof w?.tx_power_dbm === "number" ? w.tx_power_dbm : null;
  const value = draft ?? current ?? bounds?.min ?? 1;
  const dirty = draft !== null && draft !== current;
  useDirtyGuard(dirty || busy);
  const block = txPowerBlock(value, current, bounds, radioWriteBlock(fc ? { connected: fc.connected === true, armed: fc.armed ?? null } : null));

  async function apply() {
    setBusy(true);
    try {
      const res = await setWfbTxPower(value);
      if (res.persisted === false) toast.info(t("cockpit.transmit.notPersisted", { dbm: res.effective_dbm }), res.persist_error);
      else toast.ok(t("cockpit.transmit.applied", { dbm: res.effective_dbm }));
      setDraft(null);
      await qc.invalidateQueries({ queryKey: ["wfb"] });
    } catch (err) {
      const refusal = armedRefusalText(err);
      if (refusal === null) toastFromError(err, t("cockpit.transmit.failed"));
      else toast.err(t("cockpit.radio.refused"), refusal);
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle>{t("wfb.fields.txPower")}</CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        <StatRow
          label={t("settings.shared.current")}
          value={current === null ? DASH : t("cockpit.video.dbm", { dbm: current })}
          hint={bounds ? t("cockpit.transmit.ceiling", { max: bounds.max }) : undefined}
        />
        {bounds ? (
          <div className="flex items-center gap-3">
            <input
              type="range"
              aria-label={t("wfb.fields.txPower")}
              min={bounds.min}
              max={bounds.max}
              step={1}
              value={value}
              disabled={busy}
              onChange={(e) => setDraft(Number(e.target.value))}
              className="h-9 min-w-0 flex-1 accent-primary max-md:h-11"
            />
            <span className="min-w-16 whitespace-nowrap text-right font-mono text-sm tabular-nums">{t("cockpit.video.dbm", { dbm: value })}</span>
            <Button disabled={busy || block !== null} onClick={() => void apply()}>
              {t("settings.shared.apply")}
            </Button>
          </div>
        ) : null}
        {block !== null && block !== "unchanged" ? (
          <p className="text-xs text-muted-foreground">{t(`cockpit.transmit.block.${block}`)}</p>
        ) : null}
      </CardContent>
    </Card>
  );
}
