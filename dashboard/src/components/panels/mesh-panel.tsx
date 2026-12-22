import { Network } from "lucide-react";
import { useTranslation } from "react-i18next";

import {
  Card,
  CardContent,
  CardHeader,
  CardTitle,
} from "@ados/web-shared/ui/card.tsx";
import { useNow } from "@/hooks/use-now";
import { useQuery } from "@tanstack/react-query";
import { resourceQueryOptions } from "@/hooks/use-resource";
import { roleLabel } from "@ados/web-shared/enum-labels.ts";
import { meshReadEnabled } from "@/lib/node-identity";
import { liveData } from "@ados/web-shared/ui/freshness.ts";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { ApiError } from "@ados/web-shared/api-fetch.ts";
import { fmtTq } from "@ados/web-shared/format.ts";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";

// GET /api/v1/ground-station/mesh — the relay/receiver poll loop's mesh-state
// snapshot (crates/ados-groundlink mesh/state.rs), served only while fresh; the
// empty object when no current snapshot exists, 404 on a `direct` node.
interface MeshNeighbor {
  mac: string;
  iface?: string;
  /** batman-adv transmit quality, 0..255. */
  tq: number;
  last_seen_ms?: number;
}

interface MeshState {
  role?: string;
  up?: boolean;
  mesh_id?: string;
  bat_iface?: string;
  carrier?: string;
  neighbors?: MeshNeighbor[];
  selected_gateway?: string | null;
  partition?: boolean;
}

const MESH_POLL_MS = 2_000;

export function MeshPanel() {
  const { t } = useTranslation();
  const identity = useNodeIdentity();
  // A direct ground station is in no mesh: the route answers 404, so it is
  // not called at all.
  const meshRead = meshReadEnabled(identity.role);
  const mesh = useQuery({
    ...resourceQueryOptions<MeshState>("gs-mesh", "/api/v1/ground-station/mesh", MESH_POLL_MS),
    enabled: meshRead,
  });
  const now = useNow();

  const m = liveData(mesh, MESH_POLL_MS, now);
  // `{}` means the agent holds no current snapshot: the poll loop is not
  // reporting, which is not the same as "no peers".
  const current = m != null && m.up !== undefined;
  const notInMesh = !meshRead || (mesh.error instanceof ApiError && mesh.error.status === 404);
  const role = m?.role || identity.role;
  const neighbors = m?.neighbors ?? [];

  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Network className="h-3.5 w-3.5" />
          {t("panels.mesh.title")}
          <span className="ml-auto text-xs px-1.5 py-0.5 rounded border border-border text-muted-foreground">
            {roleLabel(role)}
          </span>
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-2">
        {notInMesh ? (
          <p className="text-xs text-muted-foreground">{t("panels.mesh.notInMesh")}</p>
        ) : mesh.isError ? (
          <p className="text-xs text-destructive">{t("panels.mesh.readError")}</p>
        ) : !current ? (
          <p className="text-xs text-muted-foreground">
            {mesh.isLoading ? t("panels.mesh.loading") : t("panels.mesh.noSnapshot")}
          </p>
        ) : (
          <>
            <div>
              <StatRow
                label={t("panels.mesh.carrier")}
                value={m.up ? t("panels.mesh.up") : t("panels.mesh.down")}
                tone={m.up ? undefined : "err"}
                mono={false}
              />
              <StatRow
                label={t("panels.mesh.partition")}
                value={m.partition ? t("panels.mesh.partitioned") : t("panels.mesh.joined")}
                tone={m.partition ? "warn" : undefined}
                mono={false}
              />

              <StatRow label={t("panels.mesh.gateway")} value={m.selected_gateway ?? t("panels.mesh.noneElected")} />

              <StatRow label={t("panels.mesh.meshId")} value={m.mesh_id || "—"} />

              <StatRow label={t("panels.mesh.peers")} value={neighbors.length} />
            </div>

            {neighbors.length > 0 ? (
              <ul className="pt-2 border-t border-border/50 space-y-1 text-xs font-mono max-h-32 overflow-y-auto">
                {neighbors.map((n) => (
                  <li key={n.mac} className="flex justify-between gap-2 text-muted-foreground">
                    <span className="truncate">{n.mac}</span>
                    <span>{fmtTq(n.tq)}</span>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="pt-2 border-t border-border/50 text-xs text-muted-foreground">
                {t("panels.mesh.noNeighbours")}
              </p>
            )}
          </>
        )}
      </CardContent>
    </Card>
  );
}
