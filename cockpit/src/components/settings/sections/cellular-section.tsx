// Settings → Cellular, on a ground station: its live modem (presence and facts
// polled every 10 s) and the writes through the ground-station modem routes,
// rendering each write's read-back. No other profile runs a modem manager, so
// the section does not show there. Turning the uplink off and changing the APN
// are slides; turning it on and the data cap write at once.

import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { Toggle } from "@/components/settings/widgets";
import { EmptyNote, Row, StaleBadge } from "@/components/ui/data";
import { SettingRow, TextSettingRow } from "@/components/ui/setting-row";
import {
  CELLULAR_POLL_MS,
  capMbToGb,
  changeFailedKey,
  changeSavedKey,
  modemFacts,
  parseCapGb,
  presenceKey,
  submitCellular,
  type CellularChange,
} from "@ados/web-shared/settings/cellular.ts";
import { getModemStatus, getModemView, setModem, type ModemView } from "@ados/web-shared/api/modem.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";

import { ApplyBar, SectionGroup, SlideConfirmDialog } from "./section-kit";

// An example APN value, not copy.
const APN_PLACEHOLDER = "internet";

export function CellularSection() {
  const { t } = useTranslation();
  const view = useResource(() => getModemView(), CELLULAR_POLL_MS);
  const presence = useResource(() => getModemStatus(), CELLULAR_POLL_MS);
  // A write's read-back, laid over the snapshot it was written against.
  const [readBack, setReadBack] = useState<{ of: ModemView | null; view: ModemView | null }>({
    of: null,
    view: null,
  });
  const modem = readBack.view && readBack.of === view.data ? readBack.view : view.data;

  const write = async (change: CellularChange): Promise<boolean> => {
    try {
      const next = await setModem(change);
      setReadBack({ of: view.data, view: next });
      toast.ok(t(changeSavedKey(change)));
      return true;
    } catch (err) {
      toastFromError(err, t(changeFailedKey(change)));
      return false;
    }
  };

  const facts = modem ? modemFacts(modem) : null;
  const unknown = t("settings.shared.unknown");

  return (
    <div className="flex flex-col gap-[0.6rem]">
      {view.ready && !modem ? <EmptyNote>{t("settings.cellular.readFailed")}</EmptyNote> : null}

      <SectionGroup title={t("settings.cellular.modemTitle")}>
        <Row
          label={t("settings.cellular.presence")}
          value={t(presenceKey(presence.stale ? null : presence.data))}
          left={<StaleBadge stale={view.stale || presence.stale} />}
          mono={false}
        />
        {facts ? (
          <>
            <Row label={t("settings.cellular.state")} value={facts.state ?? unknown} />
            {facts.operator ? <Row label={t("settings.cellular.operator")} value={facts.operator} /> : null}
            {facts.technology ? <Row label={t("settings.cellular.technology")} value={facts.technology} /> : null}
            {facts.signalQuality !== null ? (
              <Row label={t("settings.cellular.signal")} value={`${facts.signalQuality}%`} />
            ) : null}
            {facts.ip ? <Row label={t("settings.cellular.ip")} value={facts.ip} /> : null}
            {facts.capMb !== null && facts.capMb > 0 ? (
              <Row
                label={t("settings.cellular.dataUsed")}
                value={`${facts.usedMb ?? 0} / ${facts.capMb} MB (${facts.percent !== null ? facts.percent.toFixed(0) : "0"}%)`}
              />
            ) : (
              <Row label={t("settings.cellular.dataUsed")} value={t("settings.cellular.noCap")} mono={false} />
            )}
          </>
        ) : null}
      </SectionGroup>

      {modem ? (
        <CellularWrites
          enabled={modem.enabled === true}
          apn={typeof modem.apn === "string" ? modem.apn : ""}
          capGb={capMbToGb(facts?.capMb)}
          write={write}
        />
      ) : null}
    </div>
  );
}

/** The uplink switch, the APN and the data cap. A disable or an APN change
 *  waits in `staged` for its slide. */
function CellularWrites({
  enabled,
  apn,
  capGb,
  write,
}: {
  enabled: boolean;
  apn: string;
  /** The cap as a GB string. */
  capGb: string;
  write: (change: CellularChange) => Promise<boolean>;
}) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);
  const [staged, setStaged] = useState<CellularChange | null>(null);
  const [apnDraft, setApnDraft] = useState<string | null>(null);
  const [capDraft, setCapDraft] = useState<string | null>(null);

  const run = async (change: CellularChange) => {
    setBusy(true);
    try {
      const ok = await write(change);
      if (ok && "apn" in change) setApnDraft(null);
      if (ok && "cap_gb" in change) setCapDraft(null);
    } finally {
      setBusy(false);
    }
  };
  const submit = (change: CellularChange) =>
    submitCellular(change, { write: (c) => void run(c), stage: setStaged });

  const apnValue = apnDraft ?? apn;
  const apnDirty = apnDraft !== null && apnDraft.trim() !== apn;
  const capValue = capDraft ?? capGb;
  const capDirty = capDraft !== null && capDraft !== capGb;
  useDirtyGuard(apnDirty || capDirty, "settings-cellular");
  const capParsed = parseCapGb(capValue);

  return (
    <>
      <SectionGroup>
        <SettingRow title={t("settings.cellular.uplinkTitle")} summary={t("settings.cellular.uplinkHintGs")}>
          <Toggle
            on={enabled}
            disabled={busy}
            label={t("settings.cellular.uplinkTitle")}
            onChange={(next) => submit({ enabled: next })}
          />
        </SettingRow>
      </SectionGroup>

      <SectionGroup>
        <TextSettingRow
          title={t("settings.cellular.apn")}
          summary={t("settings.cellular.apnHintExample")}
          value={apnValue}
          placeholder={APN_PLACEHOLDER}
          enabled={!busy}
          onChange={setApnDraft}
        />
        <ApplyBar
          dirty={apnDirty}
          busy={busy}
          onApply={() => submit({ apn: apnValue.trim() })}
          onRevert={() => setApnDraft(null)}
        />
      </SectionGroup>

      <SectionGroup>
        <TextSettingRow
          title={t("settings.cellular.capLabel")}
          summary={capDirty && capParsed === null ? t("settings.cellular.capInvalid") : t("settings.cellular.capHint")}
          value={capValue}
          placeholder="0"
          inputMode="decimal"
          enabled={!busy}
          onChange={setCapDraft}
        />
        <ApplyBar
          dirty={capDirty}
          canApply={capParsed !== null}
          busy={busy}
          onApply={() => capParsed !== null && submit({ cap_gb: capParsed })}
          onRevert={() => setCapDraft(null)}
        />
      </SectionGroup>

      {staged && "enabled" in staged ? (
        <SlideConfirmDialog
          title={t("cockpit.settingsSections.cellular.disableTitle")}
          slideLabel={t("cockpit.settingsSections.cellular.disableSlide")}
          onConfirmed={() => {
            setStaged(null);
            void run(staged);
          }}
          onDismiss={() => setStaged(null)}
        >
          {t("cockpit.settingsSections.cellular.disableBody")}
        </SlideConfirmDialog>
      ) : null}

      {staged && "apn" in staged ? (
        <SlideConfirmDialog
          title={t("cockpit.settingsSections.cellular.apnTitle")}
          slideLabel={t("cockpit.settingsSections.cellular.apnSlide")}
          onConfirmed={() => {
            setStaged(null);
            void run(staged);
          }}
          onDismiss={() => setStaged(null)}
        >
          <p className="font-mono text-surface-foreground">{staged.apn}</p>
          <p>{t("cockpit.settingsSections.cellular.apnBody")}</p>
        </SlideConfirmDialog>
      ) : null}
    </>
  );
}
