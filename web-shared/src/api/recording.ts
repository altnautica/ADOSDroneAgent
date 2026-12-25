// The node's video recorder. A ground station records with its own recorder
// (`/api/v1/ground-station/recording/*`), which also lists its files; every
// other node records its own video legs (`/api/video/record/*`) and names the
// running file in `GET /api/video`.

import { apiFetch, SLOW_TIMEOUT_MS } from "../api-fetch";

export interface RecordingItem {
  filename?: string;
  size_bytes?: number;
  mtime?: number;
}

export interface RecorderState {
  /** Null while the recorder has not answered: never read as idle. */
  recording: boolean | null;
  /** Whether video is being written right now; false while a wanted recording
   * waits for the stream or for free space, null when not reported. */
  capturing: boolean | null;
  filename: string | null;
  items: readonly RecordingItem[];
}

interface GroundRecordings {
  recording?: boolean;
  capturing?: boolean;
  current_filename?: string | null;
  items?: RecordingItem[];
}

interface VideoRecorder {
  recording?: boolean | null;
  capturing?: boolean | null;
  recording_filename?: string | null;
}

export async function getRecorder(ground: boolean, signal?: AbortSignal): Promise<RecorderState> {
  if (ground) {
    const r = await apiFetch<GroundRecordings | null>("/api/v1/ground-station/recording/list", { signal });
    return {
      recording: r?.recording ?? null,
      capturing: r?.capturing ?? null,
      filename: r?.current_filename ?? null,
      items: r?.items ?? [],
    };
  }
  const v = await apiFetch<VideoRecorder | null>("/api/video", { signal });
  return { recording: v?.recording ?? null, capturing: v?.capturing ?? null, filename: v?.recording_filename ?? null, items: [] };
}

export function startRecording(ground: boolean): Promise<unknown> {
  return apiFetch(ground ? "/api/v1/ground-station/recording/start" : "/api/video/record/start", { method: "POST", timeoutMs: SLOW_TIMEOUT_MS, body: {} });
}

export function stopRecording(ground: boolean): Promise<unknown> {
  return apiFetch(ground ? "/api/v1/ground-station/recording/stop" : "/api/video/record/stop", { method: "POST", timeoutMs: SLOW_TIMEOUT_MS, body: {} });
}
