// System — the node's identity, health and box-level operations, for every
// profile. Reads the pairing info (name, mDNS reach name, profile, role), the
// status poll (version, uptime), `GET /api/system` (CPU / RAM / disk / temps),
// `GET /api/v1/diagnostics` (board identity), `GET /api/services` (the ados-*
// units) and, on a ground station, the recording list.
//
// Write actions: record start/stop, a guarded per-service restart
// (`POST /api/services/{name}/restart`) and a guarded board reboot
// (`POST /api/v1/setup/reboot`). Honest surfaces: a null reading renders a
// dash, a restart reply is judged by its body (the route answers 200 for every
// outcome), and buttons follow the next poll rather than an optimistic flip.

import { useCallback, useEffect, useState } from "react";
import { Check, Circle, Copy, Power, RotateCw, ScrollText, Square, Usb } from "lucide-react";
import { useTranslation } from "react-i18next";

import { HardwareCard } from "@/components/system/hardware-card";
import { SparklinesCard } from "@/components/system/sparklines-card";
import { FcCard } from "@/components/system/fc-card";
import { VideoCard } from "@/components/system/video-card";
import { NetworkCard } from "@/components/system/network-card";
import { RemoteAccessCard } from "@/components/system/remote-access-card";
import { StatusTilesCard } from "@/components/system/status-tiles-card";
import { ConsoleScaffold } from "@/components/ui/console-scaffold";
import { SystemCard } from "@/components/system/system-card";
import { useNow } from "@/hooks/use-now";
import { ActionButton, Dot, EmptyNote, ErrorNote, StaleBadge } from "@/components/ui/data";
import { readFailed } from "@/lib/read-failed";
import { GuardedButton } from "@/components/ui/guarded-button";
import { ListItem } from "@/components/ui/list-item";
import { fmtClock, fmtGb, fmtMb } from "@/lib/format-status";
import { maxTemp, serviceTone, shortServiceName } from "@/lib/system-ops";
import { profileWordKey, roleWordKey } from "@/lib/profile-words";
import { serviceStateKey } from "@/lib/screen-words";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { getServices, restartService } from "@ados/web-shared/api/services.ts";
import { configKeyLabel } from "@ados/web-shared/settings/config-words.ts";
import { rebootAgent } from "@ados/web-shared/api/setup-actions.ts";
import { getRecorder, startRecording, stopRecording } from "@ados/web-shared/api/recording.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { DASH, fmtBytes, fmtInt, fmtPct, fmtTemp, fmtUptime } from "@ados/web-shared/format.ts";
import "@ados/web-shared/i18n.ts";
import type { SetupStatus } from "@ados/web-shared/agent-api.generated.ts";
import type { AgentHeartbeat, DashboardSnapshot } from "@ados/web-shared/api/types.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";
import { liveResource } from "@ados/web-shared/ui/freshness.ts";
import { Meter } from "@ados/web-shared/ui/meter.tsx";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";
import { probePairingInfo, useProfile, type PairingInfoLite } from "@ados/web-shared/use-profile.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";
import { useConfigStore } from "@/stores/config-store";
import { useStatusStore } from "@/stores/status-store";
import type { ScreenAction } from "@/nav/navigator";

interface SystemResources {
  cpu_percent?: number | null;
  cpu_count?: number | null;
  memory_total_mb?: number | null;
  memory_used_mb?: number | null;
  memory_percent?: number | null;
  disk_total_gb?: number | null;
  disk_used_gb?: number | null;
  disk_percent?: number | null;
  temperatures?: Record<string, number>;
  available?: boolean;
}

const SNAPSHOT_POLL_MS = 1000;
const HEARTBEAT_POLL_MS = 5000;
const SETUP_POLL_MS = 20_000;
const PAIRING_POLL_MS = 10_000;
interface Diagnostics {
  board?: { name?: string | null; soc?: string | null; arch?: string | null; ram_total_mb?: number | null };
}

/** The node's mDNS reach name with a copy control. Only the name the agent
 *  reports avahi as publishing, never one built from the device label. */
function CopyHost({ host }: { host: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(host);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      toast.err(t("cockpit.system.copyFailed"));
    }
  };
  const Icon = copied ? Check : Copy;
  return (
    <button
      type="button"
      onClick={() => void copy()}
      aria-label={t("layout.header.copyHost", { host })}
      className="touch-target inline-flex items-center gap-[0.35rem] rounded-md px-[0.4rem] font-mono text-[0.85rem] text-surface-foreground hover:bg-input/40"
    >
      <span className="select-text">{host}</span>
      <Icon className={copied ? "h-[0.9rem] w-[0.9rem] text-ok" : "h-[0.9rem] w-[0.9rem] text-muted-foreground"} aria-hidden />
    </button>
  );
}

export function SystemScreen({ dispatch }: { dispatch: (action: ScreenAction) => void }) {
  const { t } = useTranslation();
  const status = useStatusStore((s) => s.status);
  const profile = useProfile();
  // The recorder and its file list exist only on a ground station.
  const hasRecorder = profile === "ground_station";

  const [identity, setIdentity] = useState<PairingInfoLite | null>(null);
  useEffect(() => {
    let cancelled = false;
    void probePairingInfo().then((info) => {
      if (!cancelled) setIdentity(info);
    });
    return () => {
      cancelled = true;
    };
  }, [profile]);

  const sys = useResource<SystemResources>(
    useCallback((s) => apiFetch<SystemResources>("/api/system", { signal: s }), []),
    5000,
  );
  const diag = useResource<Diagnostics>(
    useCallback((s) => apiFetch<Diagnostics>("/api/v1/diagnostics", { signal: s }), []),
    10_000,
  );
  const services = useResource(useCallback((s: AbortSignal) => getServices(s), []), 8000);
  const recording = useResource(useCallback((s: AbortSignal) => getRecorder(true, s), []), 3000, { enabled: hasRecorder });
  // The three reads the cards share, polled once here and handed down.
  const now = useNow(1000);
  const snapshot = useResource(useCallback((s: AbortSignal) => apiFetch<DashboardSnapshot>("/api/v1/dashboard/snapshot", { signal: s }), []), SNAPSHOT_POLL_MS);
  const heartbeat = useResource(useCallback((s: AbortSignal) => apiFetch<AgentHeartbeat>("/api/status", { signal: s }), []), HEARTBEAT_POLL_MS);
  const setup = useResource(useCallback((s: AbortSignal) => apiFetch<SetupStatus>("/api/v1/setup/status", { signal: s }), []), SETUP_POLL_MS);
  const pairing = useResource(useCallback((s: AbortSignal) => apiFetch<{ paired: boolean }>("/api/pairing/info", { signal: s }), []), PAIRING_POLL_MS);
  const liveSnapshot = liveResource(snapshot, SNAPSHOT_POLL_MS, now);
  const liveHeartbeat = liveResource(heartbeat, HEARTBEAT_POLL_MS, now);
  const liveSetup = liveResource(setup, SETUP_POLL_MS, now);

  const [restarting, setRestarting] = useState<string | null>(null);
  const [rebooting, setRebooting] = useState(false);
  // Settings changes a service reads only at startup: the same list the shell
  // banner shows, here as a row any input can reach.
  const pendingReboot = useConfigStore((s) => s.pendingRebootPaths);
  const [recordBusy, setRecordBusy] = useState(false);

  const serviceWord = (v: string | null | undefined) => {
    const key = serviceStateKey(v);
    return key ? t(key) : DASH;
  };

  const r = sys.data;
  const box = status?.system;
  const temp = maxTemp(r?.temperatures) ?? box?.temp_c ?? null;
  const board = diag.data?.board;
  const inventory = services.data;
  // Null while neither the recorder nor the status has said: never "idle".
  const isRecording = recording.data?.recording ?? status?.recording ?? null;
  const recordingWaits = isRecording === true && recording.data?.capturing === false;

  const restart = async (name: string) => {
    if (restarting) return;
    const short = shortServiceName(name);
    setRestarting(name);
    try {
      const verdict = await restartService(name);
      if (verdict.ok) {
        // A saved setting that waited for this service is in use now.
        useConfigStore.getState().serviceRestarted(name);
        toast.ok(verdict.message ?? t("diagnostics.services.restarted", { name: short }));
      } else toast.err(t("diagnostics.services.notRestarted", { name: short }), verdict.message ?? undefined);
    } catch (err) {
      toastFromError(err, t("diagnostics.services.restartFailed"));
    } finally {
      setRestarting(null);
      services.refresh();
    }
  };

  const reboot = async () => {
    if (rebooting) return;
    setRebooting(true);
    // If the board never goes down, return to the armed state so the operator
    // can retry rather than sit on "Rebooting…".
    window.setTimeout(() => setRebooting(false), 25_000);
    try {
      await rebootAgent();
      toast.ok(t("diagnostics.reboot.queued"), t("cockpit.system.rebootDetail"));
    } catch (err) {
      setRebooting(false);
      toastFromError(err, t("diagnostics.reboot.failed"));
    }
  };

  const toggleRecord = async () => {
    if (recordBusy) return;
    setRecordBusy(true);
    try {
      await (isRecording ? stopRecording(true) : startRecording(true));
    } catch (err) {
      toastFromError(err, t("cockpit.system.recordFailed"));
    } finally {
      setRecordBusy(false);
      recording.refresh();
    }
  };

  const role = identity?.role ?? null;
  const mdnsHost = identity?.mdns_host?.trim() || null;

  return (
    <ConsoleScaffold stale={sys.stale || services.stale}
      title={t("cockpit.system.title")}
      actions={
        <div className="flex items-center gap-[0.5rem]">
          <span className="font-mono text-[0.85rem] text-muted-foreground">{box?.agent_version ?? DASH}</span>
          <StaleBadge stale={sys.stale || services.stale} />
        </div>
      }
    >
      <div className="flex flex-col gap-[0.6rem]">
        <StatusTilesCard
          snapshot={liveSnapshot ?? undefined}
          status={liveSetup ?? undefined}
          fcVariant={liveHeartbeat?.fcVariant}
          fcReachable={liveHeartbeat?.fcReachable}
          remote={liveHeartbeat?.remote_access ?? undefined}
          pairing={liveResource(pairing, PAIRING_POLL_MS, now) ?? undefined}
        />
        <SparklinesCard
          snapshot={snapshot}
          heartbeat={heartbeat}
          liveSnapshot={liveSnapshot}
          liveHeartbeat={liveHeartbeat}
          nowMs={now}
        />
        <CardGrid>
          <SystemCard title={t("cockpit.system.identity")}>
            <StatRow label={t("cockpit.system.name")} value={identity?.name?.trim() || DASH} mono={false} />
            <StatRow label={t("cockpit.system.reachName")} value={mdnsHost ? <CopyHost host={mdnsHost} /> : DASH} />
            <StatRow
              label={t("cockpit.system.profile")}
              value={profile && profile !== "unknown" ? t(profileWordKey(profile)) : DASH}
              hint={role ? t("cockpit.system.roleHint", { role: t(roleWordKey(role)) }) : undefined}
              mono={false}
            />
            <StatRow label={t("cockpit.system.version")} value={box?.agent_version ?? DASH} />
            {/* A ground station's status carries the box's `/proc/uptime`; a drone's the agent's own. */}
            <StatRow
              label={t(profile === "ground_station" ? "cockpit.system.uptime" : "cockpit.system.agentUptime")}
              value={fmtUptime(box?.uptime_seconds)}
            />
            {board?.name ? (
              <StatRow label={t("cockpit.system.board")} value={board.name} hint={[board.soc, board.arch].filter(Boolean).join(" · ") || undefined} mono={false} />
            ) : null}
            {board?.ram_total_mb ? <StatRow label={t("cockpit.system.ramInstalled")} value={fmtMb(board.ram_total_mb)} /> : null}
            {pendingReboot.length > 0 ? (
              <StatRow
                label={t("cockpit.system.rebootToApply")}
                value={t("cockpit.system.rebootPending", {
                  paths: pendingReboot.map(configKeyLabel).join(", "),
                })}
                tone="warn"
                mono={false}
              />
            ) : null}
            <div className="flex pt-[0.6rem]">
              <GuardedButton
                label={
                  rebooting
                    ? t("diagnostics.reboot.rebooting")
                    : pendingReboot.length > 0
                      ? t("cockpit.system.rebootToApply")
                      : t("diagnostics.reboot.button")
                }
                guardLabel={t("cockpit.system.rebootGuard")}
                icon={Power}
                disabled={rebooting}
                onFired={() => void reboot()}
              />
            </div>
          </SystemCard>

          <SystemCard title={t("cockpit.system.health")} trailing={<StaleBadge stale={sys.stale} />}>
            <div className="flex flex-col gap-[0.6rem]">
              <Meter label={t("diagnostics.metrics.cpu")} ariaLabel={t("diagnostics.metrics.cpu")} value={r?.cpu_percent} display={fmtPct(r?.cpu_percent)} />
              <Meter
                label={t("diagnostics.metrics.memory")}
                ariaLabel={t("diagnostics.metrics.memory")}
                value={r?.memory_used_mb}
                max={r?.memory_total_mb ?? undefined}
                display={r?.memory_total_mb ? `${fmtMb(r?.memory_used_mb)} / ${fmtMb(r.memory_total_mb)}` : fmtPct(r?.memory_percent)}
              />
              <Meter
                label={t("diagnostics.metrics.disk")}
                ariaLabel={t("diagnostics.metrics.disk")}
                value={r?.disk_used_gb}
                max={r?.disk_total_gb ?? undefined}
                display={r?.disk_total_gb ? `${fmtGb(r?.disk_used_gb)} / ${fmtGb(r.disk_total_gb)}` : fmtPct(r?.disk_percent)}
              />
            </div>
            <div className="pt-[0.4rem]">
              <StatRow
                label={t("diagnostics.metrics.temp")}
                value={fmtTemp(temp)}
                tone={temp != null && temp >= 80 ? "err" : temp != null && temp >= 70 ? "warn" : undefined}
              />
              <StatRow label={t("cockpit.system.cores")} value={fmtInt(r?.cpu_count)} />
            </div>
          </SystemCard>

          <FcCard snapshot={snapshot.data} live={liveSnapshot != null} fcVariant={heartbeat.data?.fcVariant} />
          <VideoCard snapshot={liveSnapshot} setup={liveSetup} />
          <NetworkCard setup={liveSetup} settled={setup.ready} />
          <RemoteAccessCard remote={liveHeartbeat?.remote_access ?? undefined} />
          <HardwareCard setup={setup.data} failed={setup.stale} nowMs={now} onRescanned={setup.refresh} />

          {hasRecorder ? (
            <SystemCard title={t("cockpit.system.recording")} trailing={<StaleBadge stale={recording.stale} />}>
              {isRecording == null ? (
                readFailed(recording) ? (
                  <ErrorNote onRetry={recording.refresh}>{t("cockpit.readFailed.recording")}</ErrorNote>
                ) : (
                  <EmptyNote>{t("common.loading")}</EmptyNote>
                )
              ) : (
                <div className="flex items-center gap-[0.5rem]">
                  <Dot tone={recordingWaits ? "warn" : isRecording ? "err" : "muted"} />
                  <span className="flex-1 truncate text-[0.85rem] text-surface-foreground">
                    {recordingWaits
                      ? t("cockpit.system.recordingWaits")
                      : isRecording
                        ? (recording.data?.filename ?? t("cockpit.system.recordingNow"))
                        : t("cockpit.system.recordingIdle")}
                  </span>
                  <ActionButton
                    label={isRecording ? t("cockpit.system.stop") : t("cockpit.system.record")}
                    icon={isRecording ? Square : Circle}
                    onClick={() => void toggleRecord()}
                    variant={isRecording ? "danger" : "default"}
                    busy={recordBusy}
                  />
                </div>
              )}
              {recording.data?.items?.slice(0, 4).map((it, i) => (
                <StatRow key={(it.filename ?? "") + i} label={it.filename ?? DASH} hint={fmtClock(it.mtime)} value={fmtBytes(it.size_bytes)} />
              ))}
            </SystemCard>
          ) : null}

          <SystemCard title={t("cockpit.system.tools")}>
            <ListItem
              icon={Usb}
              headline={t("peripherals.page.title")}
              supporting={t("cockpit.system.peripheralsHint")}
              onClick={() => dispatch({ kind: "open-detail", id: "peripherals" })}
            />
            <ListItem
              icon={ScrollText}
              headline={t("logs.page.title")}
              supporting={t("cockpit.system.logsHint")}
              onClick={() => dispatch({ kind: "open-detail", id: "logs" })}
            />
          </SystemCard>

          <div className="card-grid-full">
            <SystemCard title={t("diagnostics.services.title")} trailing={<StaleBadge stale={services.stale} />}>
              {inventory && !inventory.systemdAvailable ? (
                <EmptyNote>{t("cockpit.system.noSystemd")}</EmptyNote>
              ) : inventory?.services.length ? (
                <div className="grid gap-x-[1rem] landscape:grid-cols-2">
                  {inventory.services.map((s) => (
                    <div key={s.name} className="flex items-center gap-[0.5rem] border-b border-border/50 py-[0.3rem]">
                      <Dot tone={serviceTone(s)} />
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-[0.85rem] text-surface-foreground">{shortServiceName(s.name)}</div>
                        <div className="break-words text-[0.85rem] text-muted-foreground">
                          {serviceWord(s.state)}
                          {s.memory_mb != null ? ` · ${fmtMb(s.memory_mb)}` : ""}
                        </div>
                      </div>
                      <GuardedButton
                        label={restarting === s.name ? t("cockpit.system.restarting") : t("diagnostics.services.restart")}
                        guardLabel={t("cockpit.system.restartGuard")}
                        icon={RotateCw}
                        disabled={restarting !== null}
                        onFired={() => void restart(s.name)}
                      />
                    </div>
                  ))}
                </div>
              ) : readFailed(services) ? (
                <ErrorNote onRetry={services.refresh}>{t("cockpit.readFailed.services")}</ErrorNote>
              ) : (
                <EmptyNote>{services.ready ? t("cockpit.system.noServices") : t("diagnostics.services.loading")}</EmptyNote>
              )}
            </SystemCard>
          </div>
        </CardGrid>
      </div>
    </ConsoleScaffold>
  );
}
