// The node's video recorder: what it is doing, start and stop, and on a ground
// station its newest files. A recorder that did not answer is unknown, never
// "not recording".

import { useQuery } from "@tanstack/react-query";
import { Circle, Square } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { Button } from "@/components/ui/button";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { useNow } from "@/hooks/use-now";
import { getRecorder, startRecording, stopRecording } from "@ados/web-shared/api/recording.ts";
import { toastFromError } from "@ados/web-shared/api/toast.ts";
import { DASH, fmtBytes } from "@ados/web-shared/format.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

const RECORDER_POLL_MS = 3_000;
const RECENT_FILES = 4;

export function RecorderCard() {
  const { t } = useTranslation();
  const now = useNow();
  const { profile } = useNodeIdentity();
  const ground = profile === "ground_station";
  const [busy, setBusy] = useState(false);
  const recorder = useQuery({
    queryKey: ["recorder", ground],
    queryFn: ({ signal }) => getRecorder(ground, signal),
    refetchInterval: RECORDER_POLL_MS,
    enabled: profile !== "auto",
  });
  const r = liveData(recorder, RECORDER_POLL_MS, now);
  const recording = r?.recording ?? null;
  const waiting = recording === true && r?.capturing === false;

  async function toggle() {
    setBusy(true);
    try {
      await (recording ? stopRecording(ground) : startRecording(ground));
    } catch (err) {
      toastFromError(err, t(recording ? "video.recorder.stopFailed" : "video.recorder.startFailed"));
    } finally {
      setBusy(false);
      void recorder.refetch();
    }
  }

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center justify-between gap-2">
          {t("video.recorder.title")}
          <Button size="sm" variant={recording ? "destructive" : "outline"} disabled={busy || recording === null} onClick={() => void toggle()}>
            {recording ? <Square className="h-3.5 w-3.5" /> : <Circle className="h-3.5 w-3.5" />}
            {recording ? t("video.recorder.stop") : t("video.recorder.start")}
          </Button>
        </CardTitle>
      </CardHeader>
      <CardContent>
        {recorder.isError ? (
          <ReadErrorCard message={t("cockpit.readFailed.recording")} onRetry={() => void recorder.refetch()} />
        ) : (
          <>
            <StatRow
              label={t("video.recorder.state")}
              value={recording === null ? DASH : t(waiting ? "video.recorder.waiting" : recording ? "video.recorder.recording" : "video.recorder.idle")}
              tone={waiting ? "warn" : recording ? "err" : undefined}
              mono={false}
            />
            <StatRow label={t("video.recorder.file")} value={r?.filename ?? DASH} />
            {r?.items.slice(0, RECENT_FILES).map((f, i) => (
              <StatRow key={`${f.filename ?? ""}${i}`} label={<span className="font-mono">{f.filename ?? DASH}</span>} value={fmtBytes(f.size_bytes)} />
            ))}
          </>
        )}
      </CardContent>
    </Card>
  );
}
