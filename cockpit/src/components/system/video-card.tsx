// The video pipeline on the System screen: its state, encoder settings and
// measured bitrate, why there is no picture when there is none (a ground
// station waits on the drone's WFB stream first), a still frame grabbed on
// demand from the live stream, and a jump to the Feed, which is the live
// player.

import { useCallback, useEffect, useState } from "react";
import { Image as ImageIcon, Play } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ActionButton } from "@/components/ui/data";
import type { SetupStatus } from "@ados/web-shared/agent-api.generated.ts";
import { capturedLabel, fetchSnapshot } from "@ados/web-shared/api/snapshot.ts";
import { toastFromError } from "@ados/web-shared/api/toast.ts";
import type { DashboardSnapshot } from "@ados/web-shared/api/types.ts";
import { getWfbStatus } from "@ados/web-shared/api/wfb.ts";
import { DASH, fmtBitrate, fmtNum } from "@ados/web-shared/format.ts";
import { videoIdleReason } from "@ados/web-shared/home-cards.ts";
import "@ados/web-shared/i18n.ts";
import { videoStateLabel, wfbStateLabel } from "@ados/web-shared/state-labels.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";
import { useProfile } from "@ados/web-shared/use-profile.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";
import { useNavStore } from "@/stores/nav-store";

import { SystemCard } from "./system-card";

export function VideoCard({
  snapshot,
  setup,
}: {
  /** The snapshot and setup status while live, else null. */
  snapshot: DashboardSnapshot | null;
  setup: SetupStatus | null;
}) {
  const { t } = useTranslation();
  const isGround = useProfile() === "ground_station";
  const goTab = useNavStore((s) => s.goTab);
  const wfb = useResource(useCallback(() => getWfbStatus(), []), 2000, { enabled: isGround });
  const [still, setStill] = useState<{ url: string; at: Date | null } | null>(null);
  const [grabbing, setGrabbing] = useState(false);
  useEffect(() => () => {
    if (still) URL.revokeObjectURL(still.url);
  }, [still]);

  const v = snapshot?.video;
  const access = setup?.video;
  const haveUrl = Boolean(access?.hls_url || access?.public_whep_url || access?.public_hls_url);
  const reason = v
    ? videoIdleReason({
        pipelineState: v.state,
        isGround,
        wfbPackets: wfb.data?.packets_received,
        haveStreamUrl: haveUrl,
      })
    : null;
  const wfbState = wfbStateLabel(wfb.data?.state);
  const wfbDetail = wfb.data?.actual_channel
    ? t("video.panel.wfbWaitDetailChannel", { state: wfbState, channel: wfb.data.actual_channel })
    : t("video.panel.wfbWaitDetail", { state: wfbState });

  const grab = () => {
    if (grabbing) return;
    setGrabbing(true);
    fetchSnapshot()
      .then((shot) => setStill({ url: URL.createObjectURL(shot.blob), at: shot.capturedAt }))
      .catch((err: unknown) => toastFromError(err, t("video.panel.streamUnavailable")))
      .finally(() => setGrabbing(false));
  };

  return (
    <SystemCard title={t("video.panel.title")}>
      {reason ? (
        <p className="pb-[0.4rem] text-xs text-muted-foreground">
          {t(`video.panel.${reason}`)}
          {reason === "waitingForWfb" ? ` · ${wfbDetail}` : ""}
        </p>
      ) : null}
      <StatRow label={t("video.fields.pipeline")} value={v ? videoStateLabel(v.state) : DASH} mono={false} />
      <StatRow label={t("video.fields.codec")} value={v?.codec || DASH} />
      <StatRow label={t("video.fields.res")} value={v?.width && v.height ? `${v.width}×${v.height}` : DASH} />
      <StatRow label={t("video.fields.fps")} value={v?.fps ? fmtNum(v.fps, 0) : DASH} />
      <StatRow label={t("video.fields.bitrate")} value={fmtBitrate(v?.bitrate_kbps)} />
      {still ? (
        <figure className="mt-[0.4rem] overflow-hidden rounded-md bg-letterbox">
          <img src={still.url} alt={t("video.panel.lastSnapshot")} className="aspect-video w-full object-contain" />
          <figcaption className="px-[0.4rem] py-[0.2rem] text-xs text-muted-foreground">
            {t("video.panel.snapshotOnly")}
            {still.at ? ` · ${capturedLabel(still.at)}` : ""}
          </figcaption>
        </figure>
      ) : null}
      <div className="flex gap-[0.4rem] pt-[0.6rem]">
        <ActionButton label={t("video.panel.lastSnapshot")} icon={ImageIcon} onClick={grab} busy={grabbing} disabled={v?.state !== "running"} full />
        <ActionButton label={t("panels.cockpit.enter")} icon={Play} variant="primary" onClick={() => goTab("feed")} full />
      </div>
    </SystemCard>
  );
}
