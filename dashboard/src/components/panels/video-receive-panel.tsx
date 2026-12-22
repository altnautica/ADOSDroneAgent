// The ground station's video receive state on its Radio link page, so a
// decode fault can be read next to the link that feeds it. Read-only; the
// view is shared with the cockpit (`@ados/web-shared/api/video-receive`).

import { Video } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "@/components/ui/badge";
import { useNow } from "@/hooks/use-now";
import { useResource } from "@/hooks/use-resource";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";
import {
  VIDEO_LATENCY_PATH,
  VIDEO_STATUS_PATH,
  videoReceiveView,
  type VideoLatencyWire,
  type VideoStatusWire,
} from "@ados/web-shared/api/video-receive.ts";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

const POLL_MS = 2_000;

export function VideoReceivePanel() {
  const { t } = useTranslation();
  const video = useResource<VideoStatusWire>("video-status", VIDEO_STATUS_PATH, POLL_MS);
  const latency = useResource<VideoLatencyWire>("video-latency", VIDEO_LATENCY_PATH, POLL_MS);
  const now = useNow();
  // Agent down: the last read is not shown as current.
  const live = liveData(video, POLL_MS, now);
  const view = videoReceiveView(live, liveData(latency, POLL_MS, now));

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Video className="h-3.5 w-3.5" />
          {t("cockpit.link.video.title")}
          {live === undefined && !video.isLoading && (
            <Badge variant="warning" className="ml-auto">
              {t("cockpit.stale")}
            </Badge>
          )}
        </CardTitle>
      </CardHeader>
      <CardContent>
        <StatRow label={t("cockpit.link.video.stream")} value={t(view.stateKey)} tone={view.tone} mono={false} />
        <StatRow label={t("cockpit.link.video.tracks")} value={view.tracks} />
        <StatRow label={t("cockpit.link.video.viewers")} value={view.viewers} />
        <StatRow label={t("cockpit.link.video.latency")} value={view.latency} />
      </CardContent>
    </Card>
  );
}
