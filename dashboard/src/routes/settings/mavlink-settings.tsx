import { useTranslation } from "react-i18next";

import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { SettingHead } from "@/components/settings/setting-head";
import { StatRow } from "@ados/web-shared/ui/stat-row.tsx";
import {
  ConfigEnumField,
  ConfigNumberField,
  ConfigTextField,
} from "@/components/settings/config-fields";
import { useConfig } from "@/hooks/use-config";
import {
  MAVLINK_SOURCES,
  NETWORK_TARGET_EXAMPLE,
  SERIAL_PORT_EXAMPLE,
  SOURCE_LABEL,
  toSource,
} from "@ados/web-shared/settings/mavlink.ts";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

export function MavlinkSettings() {
  const { t } = useTranslation();
  const config = useConfig();

  if (config.isLoading) {
    return <p className="text-xs text-muted-foreground">{t("settings.shared.readingConfig")}</p>;
  }
  if (config.isError) {
    return (
      <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
        {t("settings.mavlink.readFailed")}
      </div>
    );
  }

  const mav = config.data?.mavlink;
  if (!mav) {
    return (
      <Card>
        <CardContent className="pt-4 text-sm text-muted-foreground">
          {t("settings.mavlink.notExposed")}
        </CardContent>
      </Card>
    );
  }

  const source = toSource(mav.source);
  const isNetwork = source === "udp" || source === "tcp";
  const endpoints = mav.endpoints ?? [];

  return (
    <CardGrid>
      {/* FC transport source. */}
      <Card>
        <CardContent className="pt-4 space-y-4">
          <SettingHead title={t("settings.mavlink.transportTitle")} help={t("settings.mavlink.transportHint")} />
          <ConfigEnumField
            configKey="mavlink.source"
            value={source}
            options={MAVLINK_SOURCES.map((value) => ({
              value,
              label: t(SOURCE_LABEL[value].labelKey),
              description: t(SOURCE_LABEL[value].descriptionKey),
            }))}
            columns={2}
            confirm={(next) => ({
              title: t("settings.mavlink.sourceConfirmTitle"),
              description: t("settings.mavlink.sourceConfirmBody", {
                source: t(SOURCE_LABEL[next].labelKey),
              }),
            })}
          />
        </CardContent>
      </Card>

      {/* Serial / network target + baud. */}
      <Card>
        <CardContent className="pt-4 space-y-5">
          <ConfigTextField
            configKey="mavlink.serial_port"
            id="mavlink-serial-port"
            label={isNetwork ? t("settings.mavlink.networkTarget") : t("settings.mavlink.serialPort")}
            hint={
              isNetwork
                ? t("settings.mavlink.networkTargetHint")
                : t("settings.mavlink.serialPortHint")
            }
            placeholder={isNetwork ? NETWORK_TARGET_EXAMPLE : SERIAL_PORT_EXAMPLE}
            value={mav.serial_port}
            disabled={source === "auto"}
          />
          <ConfigNumberField
            configKey="mavlink.baud_rate"
            id="mavlink-baud"
            label={t("settings.mavlink.baudRate")}
            hint={t("settings.mavlink.baudRateHint")}
            value={mav.baud_rate}
            disabled={source === "auto" || isNetwork}
          />
        </CardContent>
      </Card>

      {/* Agent MAVLink identity. */}
      <Card>
        <CardContent className="pt-4 space-y-5">
          <SettingHead title={t("settings.mavlink.identityTitle")} help={t("settings.mavlink.identityHint")} />
          <ConfigNumberField
            configKey="mavlink.system_id"
            id="mavlink-system-id"
            label={t("settings.mavlink.systemId")}
            value={mav.system_id}
          />
          <ConfigNumberField
            configKey="mavlink.component_id"
            id="mavlink-component-id"
            label={t("settings.mavlink.componentId")}
            value={mav.component_id}
          />
        </CardContent>
      </Card>

      {/* Advertised endpoints — read-only (the list is not a single-key write). */}
      <Card>
        <CardContent className="pt-4 space-y-2">
          <SettingHead title={t("settings.mavlink.endpointsTitle")} help={t("settings.mavlink.endpointsHint")} />
          {endpoints.length === 0 ? (
            <p className="text-xs text-muted-foreground">
              {t("settings.mavlink.noEndpoints")}
            </p>
          ) : (
            <div>
              {endpoints.map((ep, idx) => (
                <StatRow
                  key={`${ep.type ?? "endpoint"}-${ep.port ?? idx}`}
                  label={ep.type ?? t("settings.mavlink.endpointFallback")}
                  value={`${ep.host ?? "0.0.0.0"}:${ep.port ?? "?"}${
                    ep.enabled === false ? t("settings.mavlink.disabledSuffix") : ""
                  }`}
                />
              ))}
            </div>
          )}
        </CardContent>
      </Card>

      {/* Honest absence: signing + rates + WS auth are elsewhere / not config. */}
      <p className="card-grid-full text-xs text-muted-foreground">{t("settings.mavlink.notConfiguredBody")}</p>
    </CardGrid>
  );
}
