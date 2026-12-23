// Discovery: the mDNS advertisement switch and how this node can be reached,
// read from `GET /api/v1/setup/status` and shown only as the agent advertises
// it. Turning mDNS off can withdraw the name the operator is using, so it asks
// first; turning it on writes at once.

import { useCallback } from "react";
import { Trans, useTranslation } from "react-i18next";

import { EmptyNote, Row, StaleBadge } from "@/components/ui/data";
import { SwitchSettingRow } from "@/components/ui/setting-row";
import { MDNS_KEY, SETUP_STATUS_POLL_MS, reachFacts, reachKey } from "@ados/web-shared/settings/discovery.ts";
import type { SetupStatus } from "@ados/web-shared/agent-api.generated.ts";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";
import type { AgentConfig } from "@ados/web-shared/api/types.ts";

import { SectionGroup } from "./section-kit";
import { useAgentConfig, useAskedLeaf } from "./section-hooks";

export function DiscoverySection() {
  const { t } = useTranslation();
  const { config, ready, get } = useAgentConfig();
  const { save, dialog } = useAskedLeaf();
  const status = useResource(
    useCallback((s: AbortSignal) => apiFetch<SetupStatus>("/api/v1/setup/status", { signal: s }), []),
    SETUP_STATUS_POLL_MS,
  );
  const reach = reachFacts(status.data);
  const discovery = get<AgentConfig["discovery"] | null>("discovery", null);

  let mdnsBlock;
  if (!ready) mdnsBlock = <EmptyNote>{t("settingsMore.security.readingConfig")}</EmptyNote>;
  else if (config == null) mdnsBlock = <EmptyNote>{t("settingsMore.discovery.readError")}</EmptyNote>;
  else if (!discovery) mdnsBlock = <EmptyNote>{t("settingsMore.discovery.unavailable")}</EmptyNote>;
  else
    mdnsBlock = (
      <>
        <SwitchSettingRow
          title={t("settingsMore.discovery.mdnsLabel")}
          summary={t("settingsMore.discovery.mdnsHint")}
          configKey={MDNS_KEY}
          checked={discovery.mdns_enabled}
          onChange={(next) => void save(MDNS_KEY, next)}
        />
        {dialog}
      </>
    );

  return (
    <div className="flex flex-col gap-[0.8rem]">
      <SectionGroup>{mdnsBlock}</SectionGroup>

      <SectionGroup
        title={
          <span className="flex items-center justify-between">
            {t("settingsMore.discovery.reachTitle")}
            <StaleBadge stale={status.stale && status.data != null} />
          </span>
        }
      >
        {status.data == null && status.ready ? (
          <EmptyNote>{t("settingsMore.discovery.reachReadError")}</EmptyNote>
        ) : status.data == null ? (
          <EmptyNote>{t("cockpit.settingsSections.loading")}</EmptyNote>
        ) : (
          <>
            <Row
              label={t("settingsMore.discovery.mdnsName")}
              value={reach.mdnsHost || t("settingsMore.discovery.nonePublished")}
              tone={reach.mdnsHost ? undefined : "muted"}
              hint={reach.mdnsHost ? undefined : t("settingsMore.discovery.noMdnsHint")}
            />
            {reach.hostname ? <Row label={t("settingsMore.discovery.hostname")} value={reach.hostname} /> : null}
            {reach.lanHost ? <Row label={t("settingsMore.discovery.lanHost")} value={reach.lanHost} /> : null}
            {reach.localIps.length > 0 ? (
              <Row label={t("settingsMore.discovery.lanIps")} value={reach.localIps.join(", ")} />
            ) : null}
          </>
        )}
      </SectionGroup>

      {reach.urls.length > 0 ? (
        <SectionGroup title={t("settingsMore.discovery.advertisedLinks")}>
          {reach.urls.map((entry, idx) => (
            <Row key={reachKey(entry, idx)} label={entry.label} value={entry.url} />
          ))}
          <p className="px-[0.75rem] text-[0.85rem] text-muted-foreground">
            <Trans i18nKey="settingsMore.discovery.advertisedHint" components={{ code: <span className="font-mono" /> }} />
          </p>
        </SectionGroup>
      ) : null}
    </div>
  );
}
