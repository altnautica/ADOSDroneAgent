import { Download } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Trans, useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { Button } from "@/components/ui/button";
import type { FleetInvite } from "@ados/web-shared/api/fleet-links.ts";
import { fmtUptime } from "@ados/web-shared/format.ts";
import { Card, CardContent, CardHeader, CardTitle } from "@ados/web-shared/ui/card.tsx";

export interface InviteCardProps {
  invite: FleetInvite;
  secondsLeft: number;
  /** Which network the next file is for. */
  networkChoice: ReactNode;
  /** Both reject when the station refused, after reporting it. */
  onNewFile: () => Promise<void>;
  onRevoke: () => Promise<void>;
}

/** The live join file: where it goes, how long it admits drones, and the
 *  drones that used it. */
export function InviteCard({ invite, secondsLeft, networkChoice, onNewFile, onRevoke }: InviteCardProps) {
  const { t } = useTranslation();
  const [asking, setAsking] = useState<"new" | "revoke" | null>(null);
  // The newest drone first, so the one just powered on is where the eye is.
  const joined = [...invite.joined].sort((a, b) => b.at_ms - a.at_ms);

  return (
    <Card className="h-auto">
      <CardHeader>
        <CardTitle>{t("fleetLinks.invite.title")}</CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        <p className="text-sm">
          <Trans i18nKey="fleetLinks.invite.where" components={{ code: <code className="font-mono text-xs" /> }} />
        </p>
        <dl className="flex flex-wrap gap-x-8 gap-y-2 text-sm">
          <div className="flex items-baseline gap-2">
            <dt className="text-muted-foreground">{t("fleetLinks.invite.timeLeft")}</dt>
            <dd className="font-mono tabular-nums">{fmtUptime(secondsLeft)}</dd>
          </div>
          <div className="flex items-baseline gap-2">
            <dt className="text-muted-foreground">{t("fleetLinks.invite.uses")}</dt>
            <dd className="font-mono tabular-nums">{`${invite.uses}/${invite.max_uses}`}</dd>
          </div>
        </dl>
        {invite.active ? null : <p className="text-sm text-warn">{t("fleetLinks.invite.usedUp")}</p>}
        <div aria-live="polite">
          {joined.length === 0 ? (
            <p className="text-sm text-muted-foreground">{t("fleetLinks.invite.waiting")}</p>
          ) : (
            <ul className="flex flex-wrap gap-2 text-sm">
              {joined.map((d) => (
                <li key={d.device_id} className="rounded-sm border border-border px-2 py-1">
                  {t("fleetLinks.invite.joined", { slot: d.slot, name: d.name })}
                </li>
              ))}
            </ul>
          )}
        </div>
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" onClick={() => setAsking("new")}>
            <Download aria-hidden />
            {t("fleetLinks.invite.newFile")}
          </Button>
          <Button size="sm" variant="outline" onClick={() => setAsking("revoke")}>
            {t("fleetLinks.invite.revoke")}
          </Button>
        </div>
        <ConfirmDialog
          open={asking === "new"}
          onOpenChange={(open) => {
            if (!open) setAsking(null);
          }}
          title={t("fleetLinks.invite.newTitle")}
          description={
            <div className="space-y-3">
              <p>{t("fleetLinks.invite.newBody")}</p>
              {networkChoice}
            </div>
          }
          confirmLabel={t("fleetLinks.invite.newFile")}
          onConfirm={onNewFile}
        />
        <ConfirmDialog
          open={asking === "revoke"}
          onOpenChange={(open) => {
            if (!open) setAsking(null);
          }}
          title={t("fleetLinks.invite.revokeTitle")}
          description={t("fleetLinks.invite.revokeBody")}
          confirmLabel={t("fleetLinks.invite.revoke")}
          destructive
          onConfirm={onRevoke}
        />
      </CardContent>
    </Card>
  );
}
