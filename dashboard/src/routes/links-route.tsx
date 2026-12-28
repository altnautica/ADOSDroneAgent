// Every drone on this ground station: the hotspots and radios that carry them,
// what each one streams, and the join file that lets new ones in.

import { useQuery } from "@tanstack/react-query";
import { Plus } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { FleetTable } from "@/components/fleet/fleet-table";
import { InviteCard } from "@/components/fleet/invite-card";
import { HotspotCard, RadioGroupCard } from "@/components/fleet/link-cards";
import { ReservedSlots } from "@/components/fleet/reserved-slots";
import { ReadErrorCard } from "@/components/read-error-card";
import { Button } from "@/components/ui/button";
import { useNow } from "@/hooks/use-now";
import { fleetInviteQuery, fleetIsLive, fleetMembersQuery, inviteSecondsLeft } from "@/lib/fleet-links";
import { downloadNewJoinFile } from "@/lib/join-file";
import { revokeFleetInvite, type FleetMembers, type FleetSummary } from "@ados/web-shared/api/fleet-links.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { fmtUptime } from "@ados/web-shared/format.ts";
import { toNodeMs } from "@ados/web-shared/node-clock.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { PageShell } from "@ados/web-shared/ui/page-shell.tsx";

function Counts({ s }: { s: FleetSummary }) {
  const { t } = useTranslation();
  const rows = [
    ["drones", t("fleetLinks.count.drones"), s.drones],
    ["wifi", t("fleetLinks.count.wifi"), s.wifi],
    ["radio", t("fleetLinks.count.radio"), s.rtl],
    ["offline", t("fleetLinks.count.offline"), s.offline],
    ["focus", t("fleetLinks.count.focus"), `${s.focus_used}/${s.focus_max}`],
  ] as const;
  return (
    <dl className="flex flex-wrap gap-x-8 gap-y-1 text-sm">
      {rows.map(([key, label, value]) => (
        <div key={key} className="flex items-baseline gap-2">
          <dt className="text-muted-foreground">{label}</dt>
          <dd className={cn("font-mono tabular-nums", key === "offline" && s.offline > 0 && "text-destructive")}>{value}</dd>
        </div>
      ))}
    </dl>
  );
}

/** The last fleet document; `staleS` is its age in seconds once the station
 *  has stopped answering. */
export function FleetView({ fleet, staleS, nodeMs }: { fleet: FleetMembers; staleS: number | null; nodeMs: number }) {
  const { t } = useTranslation();
  return (
    <>
      {staleS !== null ? (
        <p role="status" className="rounded-md border border-warn/40 px-3 py-2 text-sm text-warn">
          {t("fleetLinks.stale", { age: fmtUptime(staleS) })}
        </p>
      ) : null}
      <div className={cn("space-y-4", staleS !== null && "opacity-60")} data-stale={staleS !== null}>
        <Counts s={fleet.summary} />
        {fleet.hotspots.length > 0 ? (
          <CardGrid>
            {fleet.hotspots.map((h) => (
              <HotspotCard key={h.id} h={h} />
            ))}
          </CardGrid>
        ) : (
          <p className="text-sm text-muted-foreground">{t("fleetLinks.noHotspot")}</p>
        )}
        {fleet.radio_groups.length > 0 ? (
          <CardGrid>
            {fleet.radio_groups.map((g) => (
              <RadioGroupCard key={g.id} g={g} />
            ))}
          </CardGrid>
        ) : null}
        {fleet.reserved.length > 0 ? <ReservedSlots slots={fleet.reserved} /> : null}
        {fleet.members.length > 0 ? (
          <FleetTable members={fleet.members} groups={fleet.radio_groups} nodeMs={nodeMs} />
        ) : (
          <p className="text-sm text-muted-foreground">{t("fleetLinks.empty")}</p>
        )}
      </div>
    </>
  );
}

export function LinksRoute() {
  const { t } = useTranslation();
  const now = useNow();
  const members = useQuery(fleetMembersQuery);
  const invite = useQuery(fleetInviteQuery);
  const [minting, setMinting] = useState(false);

  const live = fleetIsLive(members, now);
  const staleS = live ? null : Math.max(0, (now - members.dataUpdatedAt) / 1000);

  async function newFile() {
    setMinting(true);
    try {
      await downloadNewJoinFile();
      toast.ok(t("fleetLinks.invite.downloaded"));
      void invite.refetch();
    } catch (err) {
      toastFromError(err, t("fleetLinks.invite.newFailed"));
      throw err;
    } finally {
      setMinting(false);
    }
  }

  async function revoke() {
    try {
      await revokeFleetInvite();
      toast.ok(t("fleetLinks.invite.revoked"));
      void invite.refetch();
    } catch (err) {
      toastFromError(err, t("fleetLinks.invite.revokeFailed"));
      throw err;
    }
  }

  const secondsLeft = invite.data ? inviteSecondsLeft(invite.data, toNodeMs(now)) : null;
  return (
    <PageShell
      title={t("nav.links")}
      help={t("app.pages.linksBlurb")}
      variant="wide"
      actions={
        // Without the invite's state a press could replace a file in use, so
        // the button waits for the first answer.
        invite.data && secondsLeft === null ? (
          <Button size="sm" disabled={minting} onClick={() => void newFile().catch(() => undefined)}>
            <Plus aria-hidden />
            {t("fleetLinks.invite.add")}
          </Button>
        ) : null
      }
    >
      {invite.data && secondsLeft !== null ? (
        <InviteCard invite={invite.data} secondsLeft={secondsLeft} onNewFile={newFile} onRevoke={revoke} />
      ) : invite.isError && !members.isError ? (
        <ReadErrorCard message={t("fleetLinks.invite.readFailed")} onRetry={() => void invite.refetch()} />
      ) : null}
      {members.data ? (
        <FleetView fleet={members.data} staleS={staleS} nodeMs={toNodeMs(now)} />
      ) : members.isError ? (
        <ReadErrorCard message={t("fleetLinks.readFailed")} onRetry={() => void members.refetch()} />
      ) : (
        <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
      )}
    </PageShell>
  );
}
