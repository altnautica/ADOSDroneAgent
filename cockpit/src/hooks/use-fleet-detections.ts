// Draws the selected drone's boxes on a ground station while the Feed is on
// screen. A ground node has no local vision engine: its boxes come from the
// ground station's fleet socket, which keeps the drones' detectors running only
// while somebody is connected, so a hidden page lets go of it. No-op on any
// other profile and while no drone is selected.

import { useEffect } from "react";

import { usePageVisible } from "@/hooks/use-page-visible";
import { connectFleetDetections } from "@/lib/vision-detections-ws";
import { usePilotTargetStore } from "@/stores/pilot-target-store";

export function useFleetDetections(): void {
  // Null on a drone's own cockpit.
  const deviceId = usePilotTargetStore((s) => s.deviceId);
  const visible = usePageVisible();

  useEffect(() => {
    if (!deviceId || !visible) return;
    return connectFleetDetections(deviceId);
  }, [deviceId, visible]);
}
