import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Copy, ExternalLink, Loader2, Network } from "lucide-react";
import { useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { ApiError } from "@ados/web-shared/api-fetch.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import type { TailscaleStatus } from "@ados/web-shared/agent-api.generated.ts";
import {
  TAILSCALE_ADMIN_DNS_URL,
  TAILSCALE_ADMIN_MACHINES_URL,
  TAILSCALE_INSTALL_COMMAND,
  TAILSCALE_POLL_MS,
  connectTailscale,
  fetchTailscale,
  httpsAdminUrl,
  installTailscale,
  logoutTailscale,
  setTailscaleHttps,
  tailscaleCardState,
  viaTailnet,
} from "@ados/web-shared/settings/remote-access.ts";

const QUERY_KEY = ["remote-access-tailscale"] as const;

function CopyButton({ text, label }: { text: string; label: string }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);
  return (
    <Button
      variant="outline"
      size="sm"
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(text);
          setCopied(true);
          setTimeout(() => setCopied(false), 1200);
        } catch {
          /* clipboard refused; the text stays selectable */
        }
      }}
    >
      <Copy className="h-3.5 w-3.5" />
      {copied ? t("remoteAccess.tailscale.copied") : label}
    </Button>
  );
}

function ExternalButton({ href, label, variant = "outline" }: { href: string; label: string; variant?: "outline" | "default" }) {
  return (
    <Button variant={variant} size="sm" asChild>
      <a href={href} target="_blank" rel="noreferrer">
        <ExternalLink className="h-3.5 w-3.5" />
        {label}
      </a>
    </Button>
  );
}

function LogTail({ lines }: { lines: string[] }) {
  if (lines.length === 0) return null;
  return (
    <pre className="max-h-40 overflow-auto rounded-md border border-border bg-muted/30 p-2 text-[11px] leading-snug">
      {lines.join("\n")}
    </pre>
  );
}

function Identity({ s }: { s: TailscaleStatus }) {
  const { t } = useTranslation();
  const rows: [string, string][] = [
    [t("remoteAccess.tailscale.node"), s.dns_name?.split(".")[0] ?? "—"],
    [t("remoteAccess.tailscale.tailnet"), s.tailnet ?? "—"],
    [t("remoteAccess.tailscale.ip"), s.ips[0] ?? "—"],
  ];
  return (
    <div className="grid grid-cols-[110px_1fr] gap-y-1 text-sm">
      {rows.map(([k, v]) => (
        <div key={k} className="contents">
          <span className="text-xs text-muted-foreground">{k}</span>
          <span className="font-mono truncate">{v}</span>
        </div>
      ))}
    </div>
  );
}

/** Remote access over Tailscale: install, connect, publish over HTTPS and
 *  disconnect, one state at a time from the agent's Tailscale status. */
export function TailscaleCard() {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const q = useQuery({
    queryKey: QUERY_KEY,
    queryFn: ({ signal }) => fetchTailscale(signal),
    refetchInterval: TAILSCALE_POLL_MS,
  });
  const [busy, setBusy] = useState(false);
  const [loginUrl, setLoginUrl] = useState<string | null>(null);
  const [showKey, setShowKey] = useState(false);
  const [authKey, setAuthKey] = useState("");
  const [httpsAdmin, setHttpsAdmin] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<"stop" | "logout" | null>(null);
  const tailnetSession = viaTailnet(window.location.hostname);

  async function run(action: () => Promise<TailscaleStatus>) {
    setBusy(true);
    try {
      qc.setQueryData(QUERY_KEY, await action());
    } catch (err) {
      if (err instanceof ApiError && err.status === 412) setHttpsAdmin(httpsAdminUrl(err.body));
      toastFromError(err, t("remoteAccess.tailscale.failed"));
    } finally {
      setBusy(false);
      void qc.invalidateQueries({ queryKey: QUERY_KEY });
    }
  }

  async function connect(key?: string) {
    await run(async () => {
      const res = await connectTailscale(key);
      setLoginUrl(res.auth_url);
      setAuthKey("");
      if (!res.auth_url) toast.ok(t("remoteAccess.tailscale.connected"));
      return res.status;
    });
  }

  const s = q.data;
  let body: ReactNode = null;
  if (q.isError && !s) {
    body = <p className="text-xs text-destructive">{t("remoteAccess.tailscale.readError")}</p>;
  } else if (s) {
    const state = tailscaleCardState(s);
    const link = loginUrl ?? s.auth_url;
    switch (state.kind) {
      case "absent":
        body = (
          <>
            <p className="text-sm text-muted-foreground">{t("remoteAccess.tailscale.absent")}</p>
            <Button disabled={busy} onClick={() => run(installTailscale)}>
              {t("remoteAccess.tailscale.install")}
            </Button>
          </>
        );
        break;
      case "installing":
        body = (
          <>
            <p className="flex items-center gap-2 text-sm">
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
              {t("remoteAccess.tailscale.installing")}
            </p>
            <LogTail lines={state.logTail} />
          </>
        );
        break;
      case "install_failed":
        body = (
          <>
            <LogTail lines={state.logTail} />
            <p className="text-sm text-destructive">{t("remoteAccess.tailscale.installFailed")}</p>
            <div className="flex flex-wrap items-center gap-2">
              <code className="rounded bg-muted/40 px-2 py-1 text-xs select-all">{TAILSCALE_INSTALL_COMMAND}</code>
              <CopyButton text={TAILSCALE_INSTALL_COMMAND} label={t("remoteAccess.tailscale.copy")} />
            </div>
            <Button variant="outline" disabled={busy} onClick={() => run(installTailscale)}>
              {t("remoteAccess.tailscale.install")}
            </Button>
          </>
        );
        break;
      case "disconnected":
        body = (
          <>
            <p className="text-sm text-muted-foreground">{t("remoteAccess.tailscale.disconnected")}</p>
            {link ? (
              <div className="space-y-2 rounded-md border border-border p-3">
                <p className="text-sm font-medium">{t("remoteAccess.tailscale.loginTitle")}</p>
                <p className="font-mono text-xs break-all select-all">{link}</p>
                <div className="flex flex-wrap gap-2">
                  <ExternalButton href={link} label={t("remoteAccess.tailscale.openLink")} variant="default" />
                  <CopyButton text={link} label={t("remoteAccess.tailscale.copyLink")} />
                </div>
              </div>
            ) : (
              <Button disabled={busy} onClick={() => connect()}>
                {t("remoteAccess.tailscale.connect")}
              </Button>
            )}
            {showKey ? (
              <div className="space-y-1.5">
                <Label htmlFor="ts-auth-key">{t("remoteAccess.tailscale.authKeyLabel")}</Label>
                <div className="flex items-center gap-2">
                  <Input
                    id="ts-auth-key"
                    type="password"
                    autoComplete="off"
                    placeholder={t("remoteAccess.tailscale.authKeyPlaceholder")}
                    value={authKey}
                    onChange={(e) => setAuthKey(e.target.value)}
                  />
                  <Button disabled={busy || authKey.trim() === ""} onClick={() => connect(authKey)}>
                    {t("remoteAccess.tailscale.authKeySubmit")}
                  </Button>
                </div>
              </div>
            ) : (
              <Button variant="link" size="sm" className="px-0" onClick={() => setShowKey(true)}>
                {t("remoteAccess.tailscale.useAuthKey")}
              </Button>
            )}
          </>
        );
        break;
      case "waiting_approval":
        body = (
          <>
            <p className="text-sm">{t("remoteAccess.tailscale.waitingApproval")}</p>
            <ExternalButton href={TAILSCALE_ADMIN_MACHINES_URL} label={t("remoteAccess.tailscale.openMachines")} />
          </>
        );
        break;
      case "https_off":
        body = (
          <>
            <Identity s={s} />
            <p className="text-sm">{t("remoteAccess.tailscale.httpsOff")}</p>
            <div className="flex flex-wrap gap-2">
              <ExternalButton href={httpsAdmin ?? TAILSCALE_ADMIN_DNS_URL} label={t("remoteAccess.tailscale.enableHttps")} />
              <Button variant="outline" size="sm" disabled={q.isFetching} onClick={() => void q.refetch()}>
                {t("remoteAccess.tailscale.checkAgain")}
              </Button>
            </div>
          </>
        );
        break;
      case "ready":
        body = (
          <>
            <Identity s={s} />
            <Button disabled={busy} onClick={() => run(() => setTailscaleHttps(true))}>
              {t("remoteAccess.tailscale.publish")}
            </Button>
          </>
        );
        break;
      case "published":
        body = (
          <>
            <Identity s={s} />
            <div className="space-y-1.5">
              <span className="text-xs text-muted-foreground">{t("remoteAccess.tailscale.url")}</span>
              <p className="font-mono text-sm break-all select-all">{state.url}</p>
              <div className="flex flex-wrap gap-2">
                <ExternalButton href={state.url} label={t("remoteAccess.tailscale.open")} />
                <CopyButton text={state.url} label={t("remoteAccess.tailscale.copy")} />
              </div>
            </div>
            <Button variant="outline" disabled={busy} onClick={() => setConfirm("stop")}>
              {t("remoteAccess.tailscale.stopPublishing")}
            </Button>
          </>
        );
        break;
    }
    const connected = state.kind === "https_off" || state.kind === "ready" || state.kind === "published";
    if (connected) {
      body = (
        <>
          {body}
          <Button variant="ghost" size="sm" className="text-destructive" disabled={busy} onClick={() => setConfirm("logout")}>
            {t("remoteAccess.tailscale.disconnect")}
          </Button>
        </>
      );
    }
  }

  const tailnetWarning = tailnetSession ? (
    <p className="mt-2 text-warn">{t("remoteAccess.tailscale.viaTailnet")}</p>
  ) : null;

  return (
    <Card>
      <CardContent className="pt-5 pb-5 space-y-4">
        <div className="flex items-center gap-2 text-sm font-semibold">
          <Network className="h-4 w-4" />
          {t("remoteAccess.tailscale.title")}
          {s?.version && <Badge variant="neutral">{s.version}</Badge>}
        </div>
        {body}
      </CardContent>
      <ConfirmDialog
        open={confirm === "stop"}
        onOpenChange={(open) => !open && setConfirm(null)}
        title={t("remoteAccess.tailscale.stopTitle")}
        description={
          <>
            <p>{t("remoteAccess.tailscale.stopBody")}</p>
            {tailnetWarning}
          </>
        }
        confirmLabel={t("remoteAccess.tailscale.stopPublishing")}
        destructive
        onConfirm={async () => {
          setConfirm(null);
          await run(() => setTailscaleHttps(false));
        }}
      />
      <ConfirmDialog
        open={confirm === "logout"}
        onOpenChange={(open) => !open && setConfirm(null)}
        title={t("remoteAccess.tailscale.disconnectTitle")}
        description={
          <>
            <p>{t("remoteAccess.tailscale.disconnectBody")}</p>
            {tailnetWarning}
          </>
        }
        confirmLabel={t("remoteAccess.tailscale.disconnect")}
        destructive
        onConfirm={async () => {
          setConfirm(null);
          setLoginUrl(null);
          await run(logoutTailscale);
        }}
      />
    </Card>
  );
}
