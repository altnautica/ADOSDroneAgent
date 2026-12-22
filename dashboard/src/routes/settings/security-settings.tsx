import { useQuery } from "@tanstack/react-query";
import { useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { ConfigToggle } from "@/components/settings/config-fields";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { McpTokensCard } from "@/components/settings/mcp-tokens-card";
import { SettingHead } from "@/components/settings/setting-head";
import { Badge } from "@/components/ui/badge";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { Switch } from "@/components/ui/switch";
import { useConfig } from "@/hooks/use-config";
import { usePairingInfo } from "@/hooks/use-pairing";
import { apiKeyView } from "@ados/web-shared/settings/security.ts";
import { putConfigChecked } from "@ados/web-shared/api/apply-actions.ts";
import { fetchPinStatus } from "@ados/web-shared/api/pin.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

/** Read-only state row with a coloured badge. */
function StateCard({
  title,
  children,
  badge,
  badgeVariant,
}: {
  title: string;
  children: ReactNode;
  badge: string;
  badgeVariant: "success" | "warning" | "neutral";
}) {
  return (
    <Card>
      <CardContent className="pt-4 space-y-2">
        <div className="flex items-center justify-between gap-3">
          <span className="text-sm font-semibold">{title}</span>
          <Badge variant={badgeVariant}>
            {badge}
          </Badge>
        </div>
        <div className="text-xs text-muted-foreground leading-relaxed">
          {children}
        </div>
      </CardContent>
    </Card>
  );
}

/** MAVLink WS auth enforcement: enabling it can lock out an off-box GCS that
 * presents no pairing key, so the enable path is gated behind a confirm. */
function WsEnforceToggle({ value }: { value: boolean | undefined }) {
  const { t } = useTranslation();
  const config = useConfig();
  const [checked, setChecked] = useState(value ?? false);
  const [pendingEnable, setPendingEnable] = useState(false);
  const [pendingDisable, setPendingDisable] = useState(false);

  useEffect(() => {
    setChecked(value ?? false);
  }, [value]);

  async function commit(next: boolean) {
    const previous = checked;
    setChecked(next);
    try {
      await putConfigChecked("mavlink.ws_proxy_enforce_auth", String(next));
      toast.ok(next ? t("settingsMore.security.wsEnforceOn") : t("settingsMore.security.wsEnforceOff"));
      config.refetch();
    } catch (err) {
      setChecked(previous);
      toastFromError(err, t("settingsMore.security.wsEnforceError"));
    }
  }

  // Both directions ask: on can lock out unauthenticated clients, off is a
  // downgrade.
  function onToggle(next: boolean) {
    if (next) setPendingEnable(true);
    else setPendingDisable(true);
  }

  return (
    <>
      <div className="flex min-h-9 items-center justify-between gap-4 max-md:min-h-11">
        <SettingHead title={t("settingsMore.security.wsEnforceLabel")} help={t("settingsMore.security.wsEnforceHint")} />
        <Switch
          checked={checked}
          onCheckedChange={onToggle}
          aria-label={t("settingsMore.security.wsEnforceLabel")}
        />
      </div>
      <ConfirmDialog
        open={pendingEnable}
        onOpenChange={(open) => {
          if (!open) setPendingEnable(false);
        }}
        title={t("settingsMore.security.wsEnforceConfirmTitle")}
        description={<>{t("settingsMore.security.wsEnforceConfirmBody")}</>}
        confirmLabel={t("settingsMore.security.wsEnforceConfirm")}
        destructive
        onConfirm={() => {
          setPendingEnable(false);
          return commit(true);
        }}
      />
      <ConfirmDialog
        open={pendingDisable}
        onOpenChange={setPendingDisable}
        title={t("settingsMore.security.wsDisableTitle")}
        description={t("settingsMore.security.wsDisableBody")}
        destructive
        onConfirm={() => commit(false)}
      />
    </>
  );
}

export function SecuritySettings() {
  const { t } = useTranslation();
  const config = useConfig();
  const pairing = usePairingInfo();
  const pin = useQuery({
    queryKey: ["dashboard-pin-status"],
    queryFn: ({ signal }) => fetchPinStatus(signal),
    refetchInterval: 15_000,
  });

  if (config.isLoading) {
    return <p className="text-xs text-muted-foreground">{t("settingsMore.security.readingConfig")}</p>;
  }
  if (config.isError) {
    return (
      <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
        {t("settingsMore.security.readError")}
      </div>
    );
  }

  const security = config.data?.security;
  const apiKey = apiKeyView({
    pairing: pairing.data ?? null,
    pairingError: pairing.isError,
    configuredApiKey: security?.api?.api_key,
  });

  return (
    <CardGrid>
      {/* API key — read-only state, never the value. A key is required
          exactly when the node is paired. */}
      <StateCard
        title={t("settingsMore.security.apiKeyTitle")}
        badge={
          apiKey.state === "loading"
            ? "…"
            : apiKey.state === "unknown"
              ? t("settingsMore.security.badgeUnknown")
              : apiKey.state === "required"
                ? t("settingsMore.security.badgeSet")
                : t("settingsMore.security.badgeNotSet")
        }
        badgeVariant={apiKey.state === "required" ? "success" : "neutral"}
      >
        {apiKey.state === "unknown" ? (
          <>{t("settingsMore.security.apiKeyReadError")}</>
        ) : apiKey.state === "required" ? (
          <>
            {t("settingsMore.security.apiKeySet")}
            {apiKey.configuredKey && <> {t("settingsMore.security.apiKeySecondKey")}</>}
          </>
        ) : apiKey.state === "notRequired" ? (
          <>
            {t("settingsMore.security.apiKeyNotSet")}
            {apiKey.configuredKey && <> {t("settingsMore.security.apiKeyConfiguredUnpaired")}</>}
          </>
        ) : null}
      </StateCard>

      {/* Dashboard PIN — read-only; management lives on the access gate. */}
      <StateCard
        title={t("settingsMore.security.pinTitle")}
        badge={
          pin.isLoading
            ? "…"
            : pin.isError
              ? t("settingsMore.security.badgeUnknown")
              : pin.data?.locked
                ? t("settingsMore.security.badgeLocked")
                : pin.data?.pin_set
                  ? t("settingsMore.security.badgeSet")
                  : t("settingsMore.security.badgeNotSet")
        }
        badgeVariant={
          pin.data?.locked
            ? "warning"
            : pin.data?.pin_set
              ? "success"
              : "neutral"
        }
      >
        {pin.isError ? (
          <>{t("settingsMore.security.pinReadError")}</>
        ) : pin.data?.pin_set ? (
          <>{t("settingsMore.security.pinSet")}</>
        ) : (
          <>{t("settingsMore.security.pinNotSet")}</>
        )}
      </StateCard>

      {/* Auth enforcement toggles. */}
      {security ? (
        <Card>
          <CardContent className="pt-4 space-y-5">
            <WsEnforceToggle value={config.data?.mavlink?.ws_proxy_enforce_auth} />
            <div className="border-t border-border pt-5">
              <ConfigToggle
                configKey="security.hmac_enabled"
                label={t("settingsMore.security.hmacLabel")}
                hint={t("settingsMore.security.hmacHint")}
                value={security.hmac_enabled}
                confirm={(next) => ({
                  title: next ? t("settingsMore.security.hmacOnTitle") : t("settingsMore.security.hmacOffTitle"),
                  description: next ? t("settingsMore.security.hmacOnBody") : t("settingsMore.security.hmacOffBody"),
                })}
              />
            </div>
            <div className="border-t border-border pt-5">
              <ConfigToggle
                configKey="security.setup_token_required"
                label={t("settingsMore.security.setupTokenLabel")}
                hint={t("settingsMore.security.setupTokenHint")}
                value={security.setup_token_required}
                confirm={(next) => ({
                  title: next ? t("settingsMore.security.setupTokenOnTitle") : t("settingsMore.security.setupTokenOffTitle"),
                  description: next ? t("settingsMore.security.setupTokenOnBody") : t("settingsMore.security.setupTokenOffBody"),
                })}
              />
            </div>
          </CardContent>
        </Card>
      ) : (
        <Card>
          <CardContent className="pt-4 text-sm text-muted-foreground">
            {t("settingsMore.security.flagsUnavailable")}
          </CardContent>
        </Card>
      )}

      <McpTokensCard />
    </CardGrid>
  );
}
