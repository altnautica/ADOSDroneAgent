import { useTranslation } from "react-i18next";

import { RadioCardGroup } from "@/components/ui/radio-card-group";
import type { JoinNetwork } from "@/lib/fleet-links";
import type { InviteNetwork } from "@ados/web-shared/agent-api.generated.ts";

/** Which Wi-Fi name a new join file holds: a choice while both the router and the
 *  hotspot can take drones, else the one there is. */
export function JoinNetworkChoice({
  networks,
  value,
  onChange,
}: {
  networks: readonly JoinNetwork[];
  value: InviteNetwork | undefined;
  onChange: (next: InviteNetwork) => void;
}) {
  const { t } = useTranslation();
  const named = (ssid: string | null) => (ssid === null ? undefined : t("fleetLinks.invite.holds", { ssid }));
  if (networks.length < 2) {
    const only = named(networks[0]?.ssid ?? null);
    return only ? <p>{only}</p> : null;
  }
  return (
    <div className="space-y-2">
      <p>{t("fleetLinks.invite.over")}</p>
      <RadioCardGroup
        value={value ?? null}
        onChange={onChange}
        columns={2}
        options={networks.map((n) => ({
          value: n.id,
          label: t(`fleetLinks.invite.network.${n.id}`),
          description: named(n.ssid),
        }))}
      />
    </div>
  );
}
