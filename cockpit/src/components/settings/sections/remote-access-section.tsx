// Remote access: Tailscale (install, connect, publish over HTTPS, disconnect)
// above the Cloudflare tunnel token. Publishing and stopping sit behind a
// slide because they change who can reach the node. The tunnel token is
// set-only: masked while typed, cleared after submit, never read back.

import { useCallback, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { ActionButton, EmptyNote, Row } from "@/components/ui/data";
import { SettingRow } from "@/components/ui/setting-row";
import { SlideToConfirm } from "@/components/ui/slide-to-confirm";
import { ApiError, apiFetch, SLOW_TIMEOUT_MS } from "@ados/web-shared/api-fetch.ts";
import type { TailscaleStatus } from "@ados/web-shared/agent-api.generated.ts";
import { toast } from "@ados/web-shared/api/toast.ts";
import "@ados/web-shared/i18n.ts";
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
  tunnelTokenBody,
  viaTailnet,
} from "@ados/web-shared/settings/remote-access.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";
import { SectionGroup, SlideConfirmDialog } from "./section-kit";
import { toastActionError } from "./section-hooks";

const INPUT_CLASS =
  "touch-target w-[clamp(7.5rem,40%,14rem)] rounded-md border border-border bg-input px-[0.6rem] text-[0.9rem] text-surface-foreground focus:border-primary focus:outline-none";
const DASH = "—";

interface SetupActionResult {
  ok: boolean;
  message: string;
}

export function RemoteAccessSection() {
  return (
    <div className="flex flex-col gap-[0.75rem]">
      <TailscaleGroup />
      <TunnelTokenGroup />
    </div>
  );
}

function Mono({ children }: { children: string }) {
  return <p className="px-[0.75rem] font-mono text-[0.85rem] break-all text-surface-foreground select-all">{children}</p>;
}

function Note({ children }: { children: string }) {
  return <p className="px-[0.75rem] text-[0.85rem] text-muted-foreground">{children}</p>;
}

function LogTail({ lines }: { lines: string[] }) {
  if (lines.length === 0) return null;
  return (
    <pre className="mx-[0.75rem] max-h-[10rem] overflow-auto rounded-md border border-border bg-input p-[0.5rem] text-[0.85rem] leading-snug">
      {lines.join("\n")}
    </pre>
  );
}

function Identity({ s }: { s: TailscaleStatus }) {
  const { t } = useTranslation();
  return (
    <>
      <Row label={t("remoteAccess.tailscale.node")} value={s.dns_name?.split(".")[0] ?? DASH} />
      <Row label={t("remoteAccess.tailscale.tailnet")} value={s.tailnet ?? DASH} />
      <Row label={t("remoteAccess.tailscale.ip")} value={s.ips[0] ?? DASH} />
    </>
  );
}

function TailscaleGroup() {
  const { t } = useTranslation();
  const status = useResource(useCallback((sig: AbortSignal) => fetchTailscale(sig), []), TAILSCALE_POLL_MS);
  const [override, setOverride] = useState<TailscaleStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [loginUrl, setLoginUrl] = useState<string | null>(null);
  const [authKey, setAuthKey] = useState("");
  const [httpsAdmin, setHttpsAdmin] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<"stop" | "logout" | null>(null);
  const tailnetSession = viaTailnet(window.location.hostname);

  const fresh = status.data;
  const s = override && (!fresh || override.updated_at_ms >= fresh.updated_at_ms) ? override : fresh;

  const run = async (action: () => Promise<TailscaleStatus>) => {
    if (busy) return;
    setBusy(true);
    try {
      setOverride(await action());
    } catch (err) {
      if (err instanceof ApiError && err.status === 412) setHttpsAdmin(httpsAdminUrl(err.body));
      toastActionError(err, t("remoteAccess.tailscale.failed"));
    } finally {
      setBusy(false);
      status.refresh();
    }
  };

  const connect = (key?: string) =>
    run(async () => {
      const res = await connectTailscale(key);
      setLoginUrl(res.auth_url);
      setAuthKey("");
      if (!res.auth_url) toast.ok(t("remoteAccess.tailscale.connected"));
      return res.status;
    });

  let body;
  if (!s) {
    body = status.ready ? <EmptyNote>{t("remoteAccess.tailscale.readError")}</EmptyNote> : null;
  } else {
    const state = tailscaleCardState(s);
    const link = loginUrl ?? s.auth_url;
    switch (state.kind) {
      case "absent":
        body = (
          <>
            <Note>{t("remoteAccess.tailscale.absent")}</Note>
            <div className="px-[0.75rem]">
              <ActionButton label={t("remoteAccess.tailscale.install")} variant="primary" busy={busy} onClick={() => void run(installTailscale)} />
            </div>
          </>
        );
        break;
      case "installing":
        body = (
          <>
            <Note>{t("remoteAccess.tailscale.installing")}</Note>
            <LogTail lines={state.logTail} />
          </>
        );
        break;
      case "install_failed":
        body = (
          <>
            <LogTail lines={state.logTail} />
            <Note>{t("remoteAccess.tailscale.installFailed")}</Note>
            <Mono>{TAILSCALE_INSTALL_COMMAND}</Mono>
            <div className="px-[0.75rem]">
              <ActionButton label={t("remoteAccess.tailscale.install")} busy={busy} onClick={() => void run(installTailscale)} />
            </div>
          </>
        );
        break;
      case "disconnected":
        body = (
          <>
            <Note>{t("remoteAccess.tailscale.disconnected")}</Note>
            {link ? (
              <>
                <Note>{t("remoteAccess.tailscale.loginTitle")}</Note>
                <Mono>{link}</Mono>
              </>
            ) : (
              <div className="px-[0.75rem]">
                <ActionButton label={t("remoteAccess.tailscale.connect")} variant="primary" busy={busy} onClick={() => void connect()} />
              </div>
            )}
            <SettingRow title={t("remoteAccess.tailscale.authKeyLabel")} summary={t("remoteAccess.tailscale.useAuthKey")}>
              <input
                type="password"
                autoComplete="off"
                spellCheck={false}
                value={authKey}
                disabled={busy}
                placeholder={t("remoteAccess.tailscale.authKeyPlaceholder")}
                aria-label={t("remoteAccess.tailscale.authKeyLabel")}
                onChange={(e) => setAuthKey(e.target.value)}
                className={INPUT_CLASS}
              />
            </SettingRow>
            <div className="px-[0.75rem]">
              <ActionButton
                label={t("remoteAccess.tailscale.authKeySubmit")}
                busy={busy}
                disabled={authKey.trim() === ""}
                onClick={() => void connect(authKey)}
              />
            </div>
          </>
        );
        break;
      case "waiting_approval":
        body = (
          <>
            <Note>{t("remoteAccess.tailscale.waitingApproval")}</Note>
            <Mono>{TAILSCALE_ADMIN_MACHINES_URL}</Mono>
          </>
        );
        break;
      case "https_off":
        body = (
          <>
            <Identity s={s} />
            <Note>{t("remoteAccess.tailscale.httpsOff")}</Note>
            <Note>{t("remoteAccess.tailscale.enableHttps")}</Note>
            <Mono>{httpsAdmin ?? TAILSCALE_ADMIN_DNS_URL}</Mono>
            <div className="px-[0.75rem]">
              <ActionButton label={t("remoteAccess.tailscale.checkAgain")} onClick={status.refresh} />
            </div>
          </>
        );
        break;
      case "ready":
        body = (
          <>
            <Identity s={s} />
            <div className="px-[0.75rem] pt-[0.3rem]">
              <SlideToConfirm
                label={t("cockpit.settingsSections.remoteAccess.publishSlide")}
                disabled={busy}
                onConfirmed={() => void run(() => setTailscaleHttps(true))}
              />
            </div>
          </>
        );
        break;
      case "published":
        body = (
          <>
            <Identity s={s} />
            <Row label={t("remoteAccess.tailscale.url")} />
            <Mono>{state.url}</Mono>
            <div className="px-[0.75rem]">
              <ActionButton label={t("remoteAccess.tailscale.stopPublishing")} busy={busy} onClick={() => setConfirm("stop")} />
            </div>
          </>
        );
        break;
    }
    if (state.kind === "https_off" || state.kind === "ready" || state.kind === "published") {
      body = (
        <>
          {body}
          <div className="px-[0.75rem]">
            <ActionButton label={t("remoteAccess.tailscale.disconnect")} variant="danger" busy={busy} onClick={() => setConfirm("logout")} />
          </div>
        </>
      );
    }
  }

  return (
    <SectionGroup title={t("remoteAccess.tailscale.title")}>
      {body}
      {confirm ? (
        <SlideConfirmDialog
          title={confirm === "stop" ? t("remoteAccess.tailscale.stopTitle") : t("remoteAccess.tailscale.disconnectTitle")}
          slideLabel={
            confirm === "stop"
              ? t("cockpit.settingsSections.remoteAccess.stopSlide")
              : t("cockpit.settingsSections.remoteAccess.disconnectSlide")
          }
          onDismiss={() => setConfirm(null)}
          onConfirmed={() => {
            const which = confirm;
            setConfirm(null);
            if (which === "stop") void run(() => setTailscaleHttps(false));
            else {
              setLoginUrl(null);
              void run(logoutTailscale);
            }
          }}
        >
          <p>{confirm === "stop" ? t("remoteAccess.tailscale.stopBody") : t("remoteAccess.tailscale.disconnectBody")}</p>
          {tailnetSession ? <p className="mt-[0.5rem] text-warn">{t("remoteAccess.tailscale.viaTailnet")}</p> : null}
        </SlideConfirmDialog>
      ) : null}
    </SectionGroup>
  );
}

/** Cloudflare tunnel: install a tunnel token behind a slide. */
function TunnelTokenGroup() {
  const { t } = useTranslation();
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const body = tunnelTokenBody(token);

  const submit = async () => {
    const req = tunnelTokenBody(token);
    if (!req || busy) return;
    setBusy(true);
    try {
      const res = await apiFetch<SetupActionResult>("/api/v1/setup/remote-access/cloudflare", {
        method: "POST",
        timeoutMs: SLOW_TIMEOUT_MS,
        body: req,
      });
      if (res?.ok) {
        toast.ok(res.message || t("settings.shared.cfTokenInstalled"));
        setToken("");
      } else {
        toast.err(res?.message || t("settings.shared.cfTokenRejected"));
      }
    } catch (err) {
      toastActionError(err, t("cockpit.settingsSections.residualMissing"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <SectionGroup title={t("settings.shared.cfTitle")}>
      <p className="px-[0.75rem] text-[0.85rem] text-muted-foreground">
        <Trans i18nKey="settings.shared.cfDescription" components={{ code: <code className="font-mono" /> }} />
      </p>
      <SettingRow title={t("settings.shared.cfTokenLabel")}>
        <input
          type="password"
          autoComplete="off"
          spellCheck={false}
          value={token}
          disabled={busy}
          placeholder={t("settings.shared.cfTokenPlaceholder")}
          aria-label={t("settings.shared.cfTokenLabel")}
          onChange={(e) => setToken(e.target.value)}
          className={INPUT_CLASS}
        />
      </SettingRow>
      <div className="px-[0.75rem] pt-[0.3rem]">
        <SlideToConfirm
          label={t("cockpit.settingsSections.remoteAccess.tokenSlide")}
          disabled={busy || body === null}
          onConfirmed={() => void submit()}
        />
      </div>
    </SectionGroup>
  );
}
