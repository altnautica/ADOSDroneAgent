// The compute node's cards on Home: the reconstruction service's jobs, and its
// workers, cluster, perception-offload sessions and accelerator. All of it is
// read from the extension's job API through the agent; a node that does not run
// the service says so plainly instead of showing an error.

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Boxes, ListTodo } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { Badge, type BadgeVariant } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { HEARTBEAT_POLL_MS, useHeartbeat } from "@/hooks/use-heartbeat";
import { useNow } from "@/hooks/use-now";
import {
  cancelNodeJob,
  getNodeJobs,
  getNodeOutputs,
  getNodeStatus,
  getOffloadSessions,
  isJobActive,
  isNodeServiceAbsent,
  jobStateKey,
  sessionStateKey,
  type NodeJob,
} from "@ados/web-shared/api/node.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { DASH, fmtBytes, fmtInt, fmtNum } from "@ados/web-shared/format.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { Meter } from "@ados/web-shared/ui/meter.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

const STATUS_POLL_MS = 2_000;
const JOBS_POLL_MS = 3_000;
const JOBS_KEY = ["compute", "jobs"] as const;

const JOB_VARIANT: Record<string, BadgeVariant> = {
  queued: "neutral",
  running: "info",
  done: "neutral",
  failed: "error",
  interrupted: "warning",
};

export function ComputeJobsPanel() {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const jobs = useQuery({
    queryKey: JOBS_KEY,
    queryFn: ({ signal }) => getNodeJobs(signal),
    refetchInterval: JOBS_POLL_MS,
    retry: (count, err) => !isNodeServiceAbsent(err) && count < 1,
  });
  const now = useNow();
  // Agent down: the last progress is not shown as current.
  const live = liveData(jobs, JOBS_POLL_MS, now);
  const [openId, setOpenId] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState<NodeJob | null>(null);

  async function cancel(job: NodeJob) {
    try {
      await cancelNodeJob(job.id);
      toast.ok(t("cockpit.node.cancelled"));
      await qc.invalidateQueries({ queryKey: JOBS_KEY });
    } catch (err) {
      toastFromError(err, t("cockpit.node.cancelFailed"));
      throw err;
    }
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <ListTodo className="h-3.5 w-3.5" />
          {t("cockpit.node.tabJobs")}
        </CardTitle>
      </CardHeader>
      <CardContent>
        {!live ? (
          <p className="text-sm text-muted-foreground">
            {isNodeServiceAbsent(jobs.error)
              ? t("cockpit.node.unavailable")
              : jobs.isLoading
                ? t("common.loading")
                : t("cockpit.readFailed.node")}
          </p>
        ) : live.length === 0 ? (
          <p className="text-sm text-muted-foreground">{t("cockpit.node.noJobs")}</p>
        ) : (
          <ul className="max-h-[28rem] divide-y divide-border/50 overflow-y-auto">
            {live.map((job) => (
              <JobRow
                key={job.id}
                job={job}
                open={job.id === openId}
                onToggle={() => setOpenId(job.id === openId ? null : job.id)}
                onCancel={() => setCancelling(job)}
              />
            ))}
          </ul>
        )}
      </CardContent>
      <ConfirmDialog
        open={cancelling !== null}
        onOpenChange={(open) => {
          if (!open) setCancelling(null);
        }}
        title={t("cockpit.node.cancel")}
        description={t("computeHome.cancelBody", { job: cancelling?.kind || (cancelling?.id ?? "") })}
        confirmLabel={t("cockpit.node.cancel")}
        cancelLabel={t("computeHome.keepRunning")}
        destructive
        onConfirm={() => (cancelling ? cancel(cancelling) : undefined)}
      />
    </Card>
  );
}

function JobRow({ job, open, onToggle, onCancel }: { job: NodeJob; open: boolean; onToggle: () => void; onCancel: () => void }) {
  const { t } = useTranslation();
  const stateKey = jobStateKey(job.state);
  const progress = job.state === "running" ? job.progress : null;
  return (
    <li className="py-2">
      <div className="flex items-center gap-3">
        <button
          type="button"
          onClick={onToggle}
          aria-expanded={open}
          className="flex min-h-9 min-w-0 flex-1 flex-col justify-center rounded-md text-left hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring max-md:min-h-11"
        >
          <span className="truncate text-sm">{job.kind || job.id}</span>
          <span className="truncate font-mono text-xs text-muted-foreground">{job.id}</span>
        </button>
        <Badge variant={JOB_VARIANT[job.state] ?? "neutral"}>{stateKey ? t(stateKey) : DASH}</Badge>
        {isJobActive(job.state) ? (
          <Button size="sm" variant="outline" onClick={onCancel}>
            {t("cockpit.node.cancel")}
          </Button>
        ) : null}
      </div>
      {progress !== null ? (
        <Meter
          className="pt-1.5"
          ariaLabel={job.kind || job.id}
          value={progress * 100}
          tone="ok"
          display={t("cockpit.node.progress", { pct: Math.round(progress * 100) })}
        />
      ) : null}
      {job.error ? <p className="pt-1 text-xs text-destructive">{job.error}</p> : null}
      {open ? <JobProducts jobId={job.id} /> : null}
    </li>
  );
}

function JobProducts({ jobId }: { jobId: string }) {
  const { t } = useTranslation();
  const outputs = useQuery({
    queryKey: ["compute", "outputs", jobId],
    queryFn: ({ signal }) => getNodeOutputs(jobId, signal),
    refetchInterval: JOBS_POLL_MS,
  });
  if (outputs.isError) return <p className="pt-2 text-xs text-destructive">{t("cockpit.readFailed.node")}</p>;
  if (!outputs.data) return <p className="pt-2 text-xs text-muted-foreground">{t("common.loading")}</p>;
  if (outputs.data.length === 0) return <p className="pt-2 text-xs text-muted-foreground">{t("cockpit.node.noProducts")}</p>;
  return (
    <div className="mt-2 rounded-md bg-muted/50 px-3 py-1">
      {outputs.data.map((o) => (
        <StatRow
          key={o.id}
          label={o.file ?? o.kind}
          value={[o.kind, o.format, o.sizeBytes === null ? null : fmtBytes(o.sizeBytes)].filter(Boolean).join(" · ")}
        />
      ))}
    </div>
  );
}

export function ComputeNodePanel() {
  const { t } = useTranslation();
  const status = useQuery({
    queryKey: ["compute", "status"],
    queryFn: ({ signal }) => getNodeStatus(signal),
    refetchInterval: STATUS_POLL_MS,
    retry: (count, err) => !isNodeServiceAbsent(err) && count < 1,
  });
  const present = !isNodeServiceAbsent(status.error);
  const sessions = useQuery({
    queryKey: ["compute", "sessions"],
    queryFn: ({ signal }) => getOffloadSessions(signal),
    refetchInterval: STATUS_POLL_MS,
    enabled: present && status.data !== undefined,
  });
  const heartbeat = useHeartbeat();
  const now = useNow();
  const st = liveData(status, STATUS_POLL_MS, now);
  const hb = liveData(heartbeat, HEARTBEAT_POLL_MS, now);
  const live = liveData(sessions, STATUS_POLL_MS, now) ?? [];

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Boxes className="h-3.5 w-3.5" />
          {t("computeHome.nodeTitle")}
        </CardTitle>
      </CardHeader>
      <CardContent>
        {present ? null : <p className="pb-2 text-sm text-muted-foreground">{t("cockpit.node.unavailable")}</p>}
        <StatRow label={t("cockpit.node.role")} value={st?.role ?? DASH} />
        <StatRow label={t("cockpit.node.queue")} value={fmtInt(st?.queueDepth)} />
        <StatRow label={t("cockpit.node.activeJobs")} value={fmtInt(st?.activeJobs)} />
        <StatRow label={t("cockpit.node.workersIdle")} value={fmtInt(st?.workersIdle)} />
        <StatRow label={t("cockpit.node.cluster")} value={st ? fmtInt(st.clusterSlaves + 1) : DASH} />
        <StatRow
          label={t("computeHome.accelerator")}
          value={
            hb?.hasAccelerator == null
              ? DASH
              : !hb.hasAccelerator
                ? t("computeHome.noAccelerator")
                : hb.npuTops
                  ? t("computeHome.tops", { tops: fmtNum(hb.npuTops, 0) })
                  : t("computeHome.acceleratorPresent")
          }
          mono={false}
        />
        {live.map((s) => {
          const key = sessionStateKey(s.state);
          return (
            <StatRow
              key={s.id}
              label={t("computeHome.session", { camera: s.cameraId ?? s.id })}
              hint={t("computeHome.sessionFrames", { frames: fmtInt(s.framesProcessed) })}
              value={key ? t(key) : DASH}
              tone={s.state === "stalled" ? "warn" : undefined}
              mono={false}
            />
          );
        })}
      </CardContent>
    </Card>
  );
}
