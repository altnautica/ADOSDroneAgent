import { useState } from "react";
import { Copy, Link2, Unlink, Smartphone } from "lucide-react";
import { useTranslation } from "react-i18next";

import { RfLinkCard } from "@/components/pairing/rf-link-card";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { withArmedRetry } from "@ados/web-shared/api/armed-retry.ts";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
  useDecidePhoneInvite,
  usePairingInfo,
  usePhoneInvites,
  useUnpair,
} from "@/hooks/use-pairing";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { nodeSubject } from "@ados/web-shared/enum-labels.ts";

/** The address Mission Control adds this node by, with a copy button. */
function AddInMissionControl({ host }: { host: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  return (
    <div className="space-y-1.5">
      <p className="text-sm">{t("pairing.page.addInMissionControl")}</p>
      <div className="flex flex-wrap items-center gap-2">
        <code className="rounded bg-muted/40 px-2 py-1 font-mono text-sm select-all">{host}</code>
        <Button
          variant="outline"
          size="sm"
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(host);
              setCopied(true);
              setTimeout(() => setCopied(false), 1200);
            } catch {
              /* clipboard refused; the address stays selectable */
            }
          }}
        >
          <Copy className="h-3.5 w-3.5" />
          {copied ? t("pairing.page.copied") : t("pairing.page.copy")}
        </Button>
      </div>
      <p className="text-xs text-muted-foreground">{t("pairing.page.addHint")}</p>
    </div>
  );
}

/** Phones with their own radio asking this ground station for the fleet
 *  receive keys. Nothing is shared until the operator approves one. */
function PhoneReceiversCard() {
  const { t } = useTranslation();
  const invites = usePhoneInvites();
  const decide = useDecidePhoneInvite();
  const pending = invites.data?.pending ?? [];
  return (
    <Card>
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <Smartphone className="h-3.5 w-3.5" />
          {t("pairing.phones.title")}
        </CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        <p className="text-sm text-muted-foreground">
          {t("pairing.phones.description")}
        </p>
        {invites.isError && !invites.data && (
          <p className="text-xs text-destructive">{t("pairing.phones.readError")}</p>
        )}
        {invites.data && pending.length === 0 && (
          <p className="text-sm text-muted-foreground">{t("pairing.phones.empty")}</p>
        )}
        <ul className="space-y-2">
          {pending.map((p) => (
            <li
              key={p.invite_id}
              className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border px-3 py-2"
            >
              <div className="min-w-0">
                <div className="truncate text-sm">{p.label}</div>
                <div className="font-mono text-sm tracking-wider select-all">
                  {p.phone_fingerprint}
                </div>
              </div>
              <div className="flex gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  disabled={decide.isPending}
                  onClick={() => decide.mutate({ id: p.invite_id, decision: "reject" })}
                  aria-label={t("pairing.phones.rejectLabel", { label: p.label })}
                >
                  {t("pairing.phones.reject")}
                </Button>
                <Button
                  variant="default"
                  size="sm"
                  disabled={decide.isPending}
                  onClick={() => decide.mutate({ id: p.invite_id, decision: "approve" })}
                  aria-label={t("pairing.phones.approveLabel", { label: p.label })}
                >
                  {t("pairing.phones.approve")}
                </Button>
              </div>
            </li>
          ))}
        </ul>
        {decide.isError && (
          <p className="text-xs text-destructive">
            {t("pairing.phones.decideError")}
          </p>
        )}
      </CardContent>
    </Card>
  );
}

export function PairingRoute() {
  const { t } = useTranslation();
  const info = usePairingInfo();
  const unpair = useUnpair();
  const { profile } = useNodeIdentity();
  const [confirmUnpair, setConfirmUnpair] = useState(false);
  const [armedPrompt, setArmedPrompt] = useState<{ resolve: (ok: boolean) => void } | null>(null);
  const subject = nodeSubject(profile);
  const paired = info.data?.paired === true;

  return (
    <div className="space-y-6 max-w-3xl">
      <header>
        <h1 className="text-xl font-semibold tracking-tight">{t("pairing.page.title")}</h1>
        <p className="text-sm text-muted-foreground">
          {t("pairing.page.blurb", { subject })}
        </p>
      </header>

      <Card>
        <CardHeader>
          <CardTitle className="flex items-center justify-between">
            <span className="flex items-center gap-2">
              <Link2 className="h-3.5 w-3.5" />
              {t("pairing.page.title")}
            </span>
            {paired && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => setConfirmUnpair(true)}
                disabled={unpair.isPending}
              >
                <Unlink className="h-3.5 w-3.5" />
                {t("pairing.page.unpair")}
              </Button>
            )}
          </CardTitle>
        </CardHeader>
        <CardContent>
          {info.isLoading && !info.data && (
            <p className="text-xs text-muted-foreground">{t("pairing.page.loading")}</p>
          )}
          {info.isError && !info.data && (
            <p className="text-xs text-destructive">{t("pairing.page.readError")}</p>
          )}
          {info.data &&
            (paired ? (
              <div className="space-y-2">
                <Badge variant="success">{t("pairing.page.paired")}</Badge>
                <div className="grid grid-cols-[110px_1fr] gap-y-1 text-sm">
                  <span className="text-xs text-muted-foreground">{t("pairing.page.owner")}</span>
                  <span className="font-mono truncate">{info.data.owner_id ?? "—"}</span>
                  <span className="text-xs text-muted-foreground">{t("pairing.page.paired")}</span>
                  <span className="font-mono">
                    {info.data.paired_at != null
                      ? new Date(info.data.paired_at * 1000).toLocaleString()
                      : "—"}
                  </span>
                </div>
              </div>
            ) : (
              <div className="space-y-2">
                <Badge variant="info">{t("pairing.page.awaiting")}</Badge>
                <AddInMissionControl host={info.data.mdns_host || window.location.host} />
              </div>
            ))}
          {unpair.isError && (
            <p className="pt-2 text-xs text-destructive">{t("pairing.page.unpairFailed")}</p>
          )}
        </CardContent>
      </Card>

      {(profile === "drone" || profile === "ground_station") && <RfLinkCard />}

      {profile === "ground_station" && <PhoneReceiversCard />}

      <ConfirmDialog
        open={confirmUnpair}
        onOpenChange={setConfirmUnpair}
        title={t("pairing.confirm.title", { subject })}
        description={
          <>
            <p>{t("pairing.confirm.description")}</p>
            <p className="mt-2 text-warn">{t("pairing.confirm.flightWarning")}</p>
          </>
        }
        confirmLabel={t("pairing.page.unpair")}
        destructive
        onConfirm={async () => {
          await withArmedRetry(
            (force) => unpair.mutateAsync(force),
            () => {
              setConfirmUnpair(false);
              return new Promise<boolean>((resolve) => setArmedPrompt({ resolve }));
            },
          ).catch(() => undefined);
        }}
      />
      <ConfirmDialog
        open={armedPrompt !== null}
        onOpenChange={(open) => {
          if (!open) {
            armedPrompt?.resolve(false);
            setArmedPrompt(null);
          }
        }}
        title={t("settings.profile.armedTitle")}
        description={t("settings.shared.armedOverride")}
        confirmLabel={t("pairing.page.unpair")}
        destructive
        onConfirm={() => armedPrompt?.resolve(true)}
      />
    </div>
  );
}
