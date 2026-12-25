// The setup report (what each step stored, the parameter snapshots with a
// revert each) and the end-of-wizard "Revert to snapshot" offer.

import { useTranslation } from "react-i18next";
import { ChevronRight, FileClock } from "lucide-react";

import { FOCUS_RING, HoldButton } from "./controls";
import { firmwareLabel, resultRows, revertText, snapshotTime } from "./overview";
import { revertRunning } from "./parse";
import { formatValue, setupLabel, setupText } from "./strings";
import type { SetupReport, SetupRevert, SetupSnapshot, Wizard } from "./types";
import type { FcSetupController } from "./use-fc-setup";
import { vehicleClassLabel } from "./vehicle-class";

/** When the snapshot was taken, as a local date and time (the engine names
 *  it `2026-11-24T13-09-07Z`); the file name only when it is not a time. */
function snapshotDate(s: SetupSnapshot): string {
  return snapshotTime(s.ts) ?? snapshotTime(s.file) ?? s.file;
}

/** How far the restore under way is, or how the last one ended. */
export function RevertStatus({ revert }: { revert: SetupRevert }) {
  const tone = revert.state === "failed" ? "text-err" : revert.state === "done" ? "text-ok" : "text-muted-foreground";
  return (
    <p role="status" data-testid="setup-revert" className={`rounded-xl border border-border bg-card p-[1.1em] text-[0.95em] ${tone}`}>
      {revertText(revert)}
    </p>
  );
}

export function RevertOffer({ snapshot, setup }: { snapshot: SetupSnapshot; setup: FcSetupController }) {
  return (
    <section className="flex flex-col gap-[0.7em] rounded-xl border border-border bg-card p-[1.1em]">
      <h3 className="flex items-center gap-[0.5em] text-[1.1em] font-semibold">
        <FileClock className="h-[1.1em] w-[1.1em] text-primary" aria-hidden />
        {setupText("setup.wizard.revert.title")}
      </h3>
      <p className="text-[0.95em] text-muted-foreground">
        {setupText("setup.wizard.revert.body", { date: snapshotDate(snapshot) })}
      </p>
      <div>
        <HoldButton
          style="secondary"
          label={setupText("setup.action.revert")}
          hint={setupText("setup.confirm.hold")}
          disabled={setup.busy !== null || revertRunning(setup.status)}
          onConfirm={() => void setup.revert(snapshot.file)}
        />
      </div>
    </section>
  );
}

export function ReportCard({ report, wizards, setup }: { report: SetupReport; wizards: Wizard[]; setup: FcSetupController }) {
  const { t } = useTranslation();
  const titles: Record<string, string> = {};
  for (const w of wizards) for (const s of w.steps) titles[s.step] = setupText(s.title_key, s.args);
  const steps = Object.entries(report.steps);
  const meta: Array<[string, string | null]> = [
    [t("setupWizard.report.date"), report.date ? new Date(report.date).toLocaleString() : null],
    [t("setupWizard.report.firmware"), [firmwareLabel(report.firmware), report.firmware_version].filter(Boolean).join(" ") || null],
    [t("setupWizard.report.vehicle"), vehicleClassLabel(t, report.vehicle_class)],
  ];
  return (
    <details className="group rounded-xl border border-border bg-card">
      <summary
        className={`flex min-h-[3.43em] cursor-pointer list-none items-center gap-[0.6em] rounded-xl px-[1.1em] text-[1.1em] font-semibold ${FOCUS_RING}`}
      >
        <ChevronRight className="h-[1em] w-[1em] transition-transform group-open:rotate-90" aria-hidden />
        {setupText("setup.wizard.report.title")}
      </summary>
      <div className="flex flex-col gap-[1em] px-[1.1em] pb-[1.1em]">
        <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-[1.2em] gap-y-[0.25em] text-[0.95em]">
          {meta.map(([k, v]) => (
            <div key={k} className="contents">
              <dt className="text-muted-foreground">{k}</dt>
              <dd className="text-foreground">{v ?? "—"}</dd>
            </div>
          ))}
        </dl>
        {steps.length ? (
          <div className="flex flex-col gap-[0.6em]">
            {steps.map(([stepId, values]) => (
              <div key={stepId} className="rounded-lg border border-border bg-muted/20 px-[0.9em] py-[0.6em]">
                <h4 className="mb-[0.3em] text-[0.95em] font-semibold">{titles[stepId] ?? stepId}</h4>
                <dl className="grid grid-cols-[minmax(0,1fr)_auto] gap-x-[1.2em] gap-y-[0.2em] text-[0.9em]">
                  {resultRows(values).map(([k, v]) => (
                    <div key={k} className="contents">
                      <dt className="truncate text-muted-foreground">{setupLabel("result", k)}</dt>
                      <dd className="text-right font-mono tabular-nums">{formatValue(v)}</dd>
                    </div>
                  ))}
                </dl>
              </div>
            ))}
          </div>
        ) : (
          <p className="text-[0.95em] text-muted-foreground">{t("setupWizard.report.noSteps")}</p>
        )}
        <div className="flex flex-col gap-[0.5em]">
          <h4 className="text-[0.95em] font-semibold">{t("setupWizard.report.snapshots")}</h4>
          {report.snapshots.length ? (
            report.snapshots.map((s) => (
              <div key={s.file} className="flex flex-wrap items-center justify-between gap-[0.6em] text-[0.95em]">
                <span>{snapshotDate(s)}</span>
                <HoldButton
                  style="secondary"
                  label={setupText("setup.action.revert")}
                  hint={setupText("setup.confirm.hold")}
                  disabled={setup.busy !== null || revertRunning(setup.status)}
                  onConfirm={() => void setup.revert(s.file)}
                />
              </div>
            ))
          ) : (
            <p className="text-[0.95em] text-muted-foreground">{t("setupWizard.report.noSnapshots")}</p>
          )}
        </div>
      </div>
    </details>
  );
}
