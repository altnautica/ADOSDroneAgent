// Params — the MAVLink flight controller's parameters and live sensors.
//
// Parameters: the agent's cache (`GET /api/params`), categorised by prefix and
// decorated from the offline metadata catalog for the FC (enum labels, bitmask
// flags, ranges, units). Edits are session drafts; Save writes each one in turn
// (`POST /api/params/{name}`) behind a guarded hold, and only while the FC
// itself reports disarmed (`paramWriteBlock`). Sensors: the live vehicle state
// (`GET /api/telemetry`). A Betaflight/iNav FC has no parameter cache: it is
// configured on the MSP screen.

import { nonDefault, outOfRange, paramMatches } from "@ados/web-shared/api/params-entry.ts";
import { filterByNames, useParamFilterStore } from "@/lib/param-filter";
import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import { BitmaskSheet, OptionSheet, PickerChip, ValueEntry } from "@/components/fc/fc-editors";
import { ConsoleScaffold } from "@/components/ui/console-scaffold";
import { ActionButton, EmptyNote, StaleBadge } from "@/components/ui/data";
import { SearchField } from "@/components/ui/search-field";
import { GuardedButton } from "@/components/ui/guarded-button";
import { ListItem } from "@/components/ui/list-item";
import { SettingRow, SwitchSettingRow } from "@/components/ui/setting-row";
import { TwoPane } from "@/components/ui/two-pane";
import { useFcIdentity } from "@/hooks/use-fc-identity";
import { useDraftGuard } from "@/hooks/use-draft-guard";
import { getTelemetry } from "@/lib/api";
import {
  displayValue,
  getParams,
  paramHint,
  parseEntry,
  postParam,
  saveParamDrafts,
  useParamDrafts,
  type FcIdentity,
} from "@/lib/fc-config";
import { loadParamMetadata, type ParamMetadata } from "@ados/web-shared/api/param-metadata/index.ts";
import { buildRows, categoryCounts, filterRows, formatParamValue, paramWriteBlock, type ParamRow } from "@ados/web-shared/api/params.ts";
import { toast } from "@ados/web-shared/api/toast.ts";
import "@ados/web-shared/i18n.ts";
import { Meter } from "@ados/web-shared/ui/meter.tsx";
import { useLive } from "@/hooks/use-live";
import { MavlinkReadings } from "@ados/web-shared/telemetry/mavlink-readings.tsx";
import { useResource } from "@ados/web-shared/use-resource.ts";

const PARAMS_POLL_MS = 10_000;
const TELEMETRY_POLL_MS = 1000;

/** The metadata catalog for the FC, loaded once per firmware type. */
function useParamMetadata(firmwareType: FcIdentity["firmwareType"] | undefined): Map<string, ParamMetadata> | null {
  const [meta, setMeta] = useState<{ key: string; map: Map<string, ParamMetadata> } | null>(null);
  useEffect(() => {
    if (!firmwareType || firmwareType === "unknown") return;
    let live = true;
    loadParamMetadata({ firmwareType })
      .then((map) => {
        if (live) setMeta({ key: firmwareType, map });
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [firmwareType]);
  return meta && meta.key === firmwareType ? meta.map : null;
}

export function ParamsScreen() {
  const { t } = useTranslation();
  const [tab, setTab] = useState(0);
  const identity = useFcIdentity();
  const msp = identity.data?.msp ?? null;

  let body;
  if (msp) body = <EmptyNote>{t("cockpit.params.mspFc")}</EmptyNote>;
  else if (tab === 0) body = <ParametersTab identity={identity.data} />;
  else body = <SensorsTab />;

  return (
    <ConsoleScaffold stale={identity.stale}
      title={t("cockpit.params.title")}
      tabs={[t("telemetry.tabs.parameters"), t("telemetry.tabs.sensors")]}
      selectedTab={tab}
      onSelectTab={setTab}
      actions={<StaleBadge stale={identity.stale} />}
    >
      {body}
    </ConsoleScaffold>
  );
}

type Editing = { kind: "enum" | "bits"; row: ParamRow } | null;

function ParametersTab({ identity }: { identity: FcIdentity | null }) {
  const { t } = useTranslation();
  const params = useResource(useCallback((s: AbortSignal) => getParams(s), []), PARAMS_POLL_MS);
  const meta = useParamMetadata(identity?.firmwareType);
  const { drafts, setDraft, clearAll, discardDraft } = useParamDrafts();
  const [category, setCategory] = useState<string | null>(null);
  const [picked, setPicked] = useState(false);
  const [search, setSearch] = useState("");
  const [modifiedOnly, setModifiedOnly] = useState(false);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  const [editing, setEditing] = useState<Editing>(null);

  const writeBlock = paramWriteBlock(identity?.armed);
  const dirtyCount = drafts.size;
  // Drafts survive moving between screens; leaving with any asks first, and a
  // "discard" there drops them.
  useDraftGuard(dirtyCount > 0, "params", clearAll);

  const rows = useMemo(() => buildRows(params.data?.params ?? {}), [params.data]);
  const counts = useMemo(() => categoryCounts(rows), [rows]);
  // An alert's "Open parameters" names the rows to show; the category list
  // does not narrow them further.
  const nameFilter = useParamFilterStore((s) => s.names);
  const clearNameFilter = useParamFilterStore((s) => s.clear);
  const visible = useMemo(
    () =>
      filterRows([...filterByNames(rows, nameFilter)], {
        category: nameFilter ? null : category,
        search: "",
        modifiedOnly,
        modified: new Set(drafts.keys()),
      }).filter((r) => paramMatches(r.name, meta?.get(r.name), search)),
    [rows, nameFilter, category, search, modifiedOnly, drafts, meta],
  );

  async function save() {
    setProgress({ done: 0, total: drafts.size });
    const out = await saveParamDrafts(drafts, postParam, (done, total) => setProgress({ done, total }));
    for (const name of out.acked) discardDraft(name);
    // A parameter the FC reads only at boot is written but not yet live.
    if (out.acked.some((name) => meta?.get(name)?.rebootRequired)) {
      toast.info(t("cockpit.params.rebootNeeded"));
    }
    for (const f of out.failed) toast.err(t("telemetry.params.saveItemFailed", { name: f.name }), f.message);
    setProgress(null);
    params.refresh();
    if (out.failed.length === 0 && out.pending.length === 0) {
      toast.ok(t("telemetry.params.savedCount", { count: out.acked.length }));
    } else {
      toast.info(
        t("telemetry.params.savedPartial", { ok: out.acked.length, failed: out.failed.length, pending: out.pending.length }),
        t("cockpit.params.savedPartialHint"),
      );
    }
  }

  const data = params.data;
  if (!params.ready) return <EmptyNote>{t("telemetry.params.loading")}</EmptyNote>;
  if (!data && params.error) {
    return (
      <div className="flex flex-col items-start gap-[0.5rem]">
        <EmptyNote>{t("telemetry.params.serviceUnreachable")}</EmptyNote>
        <ActionButton label={t("cockpit.fc.retry")} onClick={params.refresh} />
      </div>
    );
  }
  if (rows.length === 0) {
    if (data?.priming) {
      const got = data.progress?.got ?? 0;
      const expected = data.progress?.expected ?? 0;
      return (
        <div className="flex flex-col gap-[0.4rem]">
          <EmptyNote>{t("telemetry.params.priming")}</EmptyNote>
          <div className="text-[0.85rem] text-muted-foreground">
            {t("telemetry.params.primingProgress", { got, expected: expected || "?" })}
          </div>
          {expected > 0 ? <Meter ariaLabel={t("telemetry.params.priming")} value={got} max={expected} tone="ok" /> : null}
        </div>
      );
    }
    if (data?.priming_timeout || data?.priming_send_failed) {
      return (
        <div className="flex flex-col gap-[0.4rem]">
          <EmptyNote>{t("telemetry.params.fcUnreachable")}</EmptyNote>
          <div className="text-[0.85rem] text-muted-foreground">
            {data.priming_send_failed ? t("telemetry.params.primingSendFailed") : t("telemetry.params.primingTimeout")}
          </div>
        </div>
      );
    }
    return (
      <div className="flex flex-col gap-[0.4rem]">
        <EmptyNote>{t("telemetry.params.emptyTitle")}</EmptyNote>
        <div className="text-[0.85rem] text-muted-foreground">{t("telemetry.params.emptyBody")}</div>
      </div>
    );
  }

  const categories = (
    <div className="flex flex-col gap-[0.15rem] pr-[0.4rem]">
      <ListItem
        headline={t("telemetry.params.all")}
        trailing={<span className="font-mono text-[0.85rem]">{rows.length}</span>}
        selected={category === null}
        onClick={() => {
          setCategory(null);
          setPicked(true);
        }}
      />
      {Object.entries(counts)
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([cat, n]) => (
          <ListItem
            key={cat}
            headline={<span className="font-mono">{cat}</span>}
            trailing={<span className="font-mono text-[0.85rem]">{n}</span>}
            selected={category === cat}
            onClick={() => {
              setCategory(cat);
              setPicked(true);
            }}
          />
        ))}
    </div>
  );

  const list = (
    <div className="flex flex-col gap-[0.1rem] pl-[0.4rem]">
      {visible.length === 0 ? <EmptyNote>{t("telemetry.params.noMatch")}</EmptyNote> : null}
      {visible.map((row) => {
        const m = meta?.get(row.name);
        const draft = drafts.get(row.name);
        const current = draft ? draft.draft : row.value;
        const hint = paramHint(m);
        const def = nonDefault(current, m);
        const summary = [m?.humanName, displayValue(current, m), def == null ? null : t("cockpit.params.nonDefault", { value: formatParamValue(def) }), hint]
          .filter(Boolean)
          .join(" · ");
        const readOnly = m?.readOnly === true;
        let control;
        if (m?.values && m.values.size > 0) {
          control = (
            <PickerChip
              text={m.values.get(current) ?? t("fc.enum.custom", { value: formatParamValue(current) })}
              label={row.name}
              dirty={!!draft}
              disabled={readOnly}
              onOpen={() => setEditing({ kind: "enum", row })}
            />
          );
        } else if (m?.bitmask && m.bitmask.size > 0) {
          control = (
            <PickerChip
              text={t("telemetry.params.setBits")}
              label={row.name}
              dirty={!!draft}
              disabled={readOnly}
              onOpen={() => setEditing({ kind: "bits", row })}
            />
          );
        } else {
          control = (
            <ValueEntry
              value={formatParamValue(current)}
              label={row.name}
              dirty={!!draft}
              disabled={readOnly}
              onCommit={(text) => {
                const v = parseEntry(text);
                const range = v === null ? null : outOfRange(v, m);
                if (v === null) toast.err(t("cockpit.params.badNumber", { name: row.name }));
                else if (range) toast.err(t("cockpit.params.outOfRange", { name: row.name, min: range.min, max: range.max }));
                else setDraft(row.name, row.value, v);
              }}
            />
          );
        }
        return (
          <SettingRow
            key={row.name}
            title={<span className="font-mono" title={m?.humanName || m?.description || row.name}>{row.name}</span>}
            summary={summary}
          >
            {control}
          </SettingRow>
        );
      })}
    </div>
  );

  const editingMeta = editing ? meta?.get(editing.row.name) : undefined;
  const editingValue = editing ? (drafts.get(editing.row.name)?.draft ?? editing.row.value) : 0;

  return (
    <div className="flex h-full min-h-0 flex-col gap-[0.5rem]">
      <div className="flex flex-wrap items-center gap-[0.5rem]">
        <SearchField value={search} onChange={setSearch} placeholder={t("telemetry.params.searchPlaceholder")} />
        <div className="min-w-[12rem]">
          <SwitchSettingRow title={t("telemetry.params.modifiedOnly")} checked={modifiedOnly} onChange={setModifiedOnly} />
        </div>
        <ActionButton
          label={t("telemetry.params.discard")}
          disabled={dirtyCount === 0 || progress !== null}
          onClick={clearAll}
        />
        <GuardedButton
          label={
            progress
              ? t("cockpit.params.saving", { done: progress.done, total: progress.total })
              : t("telemetry.params.saveButton", { n: dirtyCount || "" })
          }
          guardLabel={t("cockpit.params.saveGuard", { count: dirtyCount })}
          disabled={dirtyCount === 0 || progress !== null || writeBlock !== null}
          onFired={() => void save()}
        />
      </div>
      {writeBlock && dirtyCount > 0 ? <p className="text-[0.85rem] text-warn">{writeBlock}</p> : null}
      {dirtyCount > 0 && !writeBlock ? (
        <p className="text-[0.85rem] text-muted-foreground">{t("telemetry.params.confirmWarning")}</p>
      ) : null}
      {nameFilter ? (
        <div className="flex flex-wrap items-center gap-[0.5rem]" data-testid="params-name-filter">
          <span className="rounded-full border border-border px-[0.6rem] py-[0.2rem] text-[0.85rem]">
            {t("cockpit.params.filtered", { count: nameFilter.length })}
          </span>
          <ActionButton label={t("cockpit.params.clearFilter")} onClick={clearNameFilter} />
        </div>
      ) : null}
      <div className="min-h-0 flex-1">
        <TwoPane showDetailInPortrait={picked || nameFilter !== null} list={categories} detail={list} />
      </div>
      {editing?.kind === "enum" && editingMeta?.values ? (
        <OptionSheet
          title={editing.row.name}
          options={[...editingMeta.values.entries()]
            .sort((a, b) => a[0] - b[0])
            .map(([code, label]) => ({ key: String(code), label: `${formatParamValue(code)}: ${label}` }))}
          selected={String(editingValue)}
          onPick={(key) => setDraft(editing.row.name, editing.row.value, Number(key))}
          onDismiss={() => setEditing(null)}
        />
      ) : null}
      {editing?.kind === "bits" && editingMeta?.bitmask ? (
        <BitmaskSheet
          name={editing.row.name}
          bitmask={editingMeta.bitmask}
          value={editingValue}
          onApply={(next) => setDraft(editing.row.name, editing.row.value, next)}
          onDismiss={() => setEditing(null)}
        />
      ) : null}
    </div>
  );
}

function SensorsTab() {
  const { t } = useTranslation();
  const tel = useResource(useCallback((s: AbortSignal) => getTelemetry(s), []), TELEMETRY_POLL_MS);
  const v = useLive(tel, TELEMETRY_POLL_MS);
  if (tel.ready && !v) return <EmptyNote>{t("telemetry.sensors.readFailed")}</EmptyNote>;
  return <MavlinkReadings reading={v} />;
}
