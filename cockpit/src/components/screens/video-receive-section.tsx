// The ground station's video receive state on its Radio link screen, so a
// decode fault can be read next to the link that feeds it. Read-only; the
// view is shared with the dashboard (`@/shared/api/video-receive`).

import { useCallback } from "react";
import { useTranslation } from "react-i18next";

import { Dot, Row, SectionHeader } from "@/components/ui/data";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import {
  VIDEO_LATENCY_PATH,
  VIDEO_STATUS_PATH,
  videoReceiveView,
  type VideoLatencyWire,
  type VideoStatusWire,
} from "@ados/web-shared/api/video-receive.ts";
import "@ados/web-shared/i18n.ts";
import { useLive } from "@/hooks/use-live";
import { useResource } from "@ados/web-shared/use-resource.ts";

const RECEIVE_POLL_MS = 2000;

export function VideoReceiveSection() {
  const { t } = useTranslation();
  const video = useResource<VideoStatusWire>(
    useCallback((s) => apiFetch<VideoStatusWire>(VIDEO_STATUS_PATH, { signal: s }), []),
    RECEIVE_POLL_MS,
  );
  const latency = useResource<VideoLatencyWire>(
    useCallback((s) => apiFetch<VideoLatencyWire>(VIDEO_LATENCY_PATH, { signal: s }), []),
    RECEIVE_POLL_MS,
  );
  const view = videoReceiveView(useLive(video, RECEIVE_POLL_MS), useLive(latency, RECEIVE_POLL_MS));

  return (
    <>
      <SectionHeader>{t("cockpit.link.video.title")}</SectionHeader>
      <Row label={t("cockpit.link.video.stream")} left={<Dot tone={view.tone} />} value={t(view.stateKey)} tone={view.tone} />
      <Row label={t("cockpit.link.video.tracks")} value={view.tracks} />
      <Row label={t("cockpit.link.video.viewers")} value={view.viewers} />
      <Row label={t("cockpit.link.video.latency")} value={view.latency} hint={t("cockpit.link.video.latencyHint")} />
    </>
  );
}
