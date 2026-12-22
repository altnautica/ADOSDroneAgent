import {
  Activity,
  Aperture,
  BatteryMedium,
  Boxes,
  Cpu,
  Eye,
  Fingerprint,
  Globe,
  HeartPulse,
  Lock,
  Monitor,
  Network,
  Radar,
  Route,
  Signal,
  UserCog,
  Wifi,
  Wrench,
  type LucideIcon,
} from "lucide-react";
import type { ParseKeys } from "i18next";
import { Suspense } from "react";
import { useTranslation } from "react-i18next";
import { NavLink, Outlet, useLocation, useNavigate } from "react-router-dom";

import { RouteFallback } from "@/components/route-fallback";
import { useNodeHostKind } from "@/hooks/use-node-host-kind";
import { useNodeProfile } from "@/hooks/use-node-profile";
import { useStatus } from "@/hooks/use-status";
import { settingsPageVisible } from "@/lib/settings-visibility";
import { cn } from "@ados/web-shared/ui/cn.ts";
import { HelpTip } from "@ados/web-shared/ui/help-tip.tsx";

// The settings nav is grouped: a small group header over its section links.
// The group set and order mirror Mission Control's node settings, so both
// reach the same pages under the same headers. Which node sees which page is
// decided once, in the route table.
const GROUPS = [
  "layout.settings.groupIdentity",
  "layout.settings.groupLink",
  "layout.settings.groupVideo",
  "layout.settings.groupRemote",
  "layout.settings.groupSystem",
] as const satisfies readonly ParseKeys[];

interface SectionLink {
  to: string;
  labelKey: ParseKeys;
  icon: LucideIcon;
  /** What the page is for, behind its title's info icon. */
  helpKey: ParseKeys;
  group: (typeof GROUPS)[number];
}

const SECTIONS: readonly SectionLink[] = [
  { to: "/settings/profile", labelKey: "nav.profile", icon: UserCog, helpKey: "layout.settings.profileBlurb", group: "layout.settings.groupIdentity" },
  { to: "/settings/network", labelKey: "nav.network", icon: Wifi, helpKey: "layout.settings.networkBlurb", group: "layout.settings.groupLink" },
  { to: "/settings/cellular", labelKey: "nav.cellular", icon: Signal, helpKey: "layout.settings.cellularBlurb", group: "layout.settings.groupLink" },
  { to: "/settings/mac-pin", labelKey: "nav.macPin", icon: Fingerprint, helpKey: "layout.settings.macPinBlurb", group: "layout.settings.groupLink" },
  { to: "/settings/discovery", labelKey: "nav.discovery", icon: Radar, helpKey: "layout.settings.discoveryBlurb", group: "layout.settings.groupLink" },
  { to: "/settings/mavlink", labelKey: "nav.mavlink", icon: Route, helpKey: "layout.settings.mavlinkBlurb", group: "layout.settings.groupLink" },
  { to: "/settings/vision", labelKey: "nav.vision", icon: Eye, helpKey: "layout.settings.visionBlurb", group: "layout.settings.groupVideo" },
  { to: "/settings/camera", labelKey: "nav.camera", icon: Monitor, helpKey: "layout.settings.cameraBlurb", group: "layout.settings.groupVideo" },
  { to: "/settings/capture", labelKey: "nav.capture", icon: Aperture, helpKey: "layout.settings.captureBlurb", group: "layout.settings.groupVideo" },
  { to: "/settings/sensors", labelKey: "nav.sensors", icon: Activity, helpKey: "layout.settings.sensorsBlurb", group: "layout.settings.groupVideo" },
  { to: "/settings/swarm", labelKey: "nav.swarm", icon: Boxes, helpKey: "layout.settings.swarmBlurb", group: "layout.settings.groupVideo" },
  { to: "/settings/remote-access", labelKey: "nav.remoteAccess", icon: Network, helpKey: "layout.settings.remoteAccessBlurb", group: "layout.settings.groupRemote" },
  { to: "/settings/region", labelKey: "nav.region", icon: Globe, helpKey: "layout.settings.regionBlurb", group: "layout.settings.groupSystem" },
  { to: "/settings/aircraft-setup", labelKey: "nav.aircraftSetup", icon: Wrench, helpKey: "layout.settings.aircraftSetupBlurb", group: "layout.settings.groupSystem" },
  { to: "/settings/battery", labelKey: "nav.battery", icon: BatteryMedium, helpKey: "layout.settings.batteryBlurb", group: "layout.settings.groupSystem" },
  { to: "/settings/self-heal", labelKey: "nav.selfHeal", icon: HeartPulse, helpKey: "layout.settings.selfHealBlurb", group: "layout.settings.groupSystem" },
  { to: "/settings/security", labelKey: "nav.security", icon: Lock, helpKey: "layout.settings.securityBlurb", group: "layout.settings.groupSystem" },
  { to: "/settings/display", labelKey: "nav.display", icon: Monitor, helpKey: "layout.settings.displayBlurb", group: "layout.settings.groupSystem" },
  { to: "/settings/advanced", labelKey: "nav.advanced", icon: Cpu, helpKey: "layout.settings.advancedBlurb", group: "layout.settings.groupSystem" },
];

export function SettingsLayout() {
  const { t } = useTranslation();
  const profile = useNodeProfile();
  const { pathname } = useLocation();
  const navigate = useNavigate();
  // Settings sections read the setup status; the layout keeps it fresh while
  // any settings page is open.
  useStatus({ poll: true });
  const host = useNodeHostKind();
  const groups = GROUPS.map((group) => ({
    group,
    links: SECTIONS.filter((s) => s.group === group && settingsPageVisible(s.to, profile, host)),
  })).filter((g) => g.links.length > 0);
  const current = SECTIONS.find((s) => pathname === s.to || pathname.startsWith(`${s.to}/`));
  const title = current ? t(current.labelKey) : t("layout.settings.title");

  return (
    <div>
      <a
        href="#settings-content"
        className="sr-only focus:not-sr-only focus:absolute focus:z-50 focus:rounded-md focus:bg-background focus:px-3 focus:py-2 focus:ring-1 focus:ring-ring"
      >
        {t("layout.settings.skipToContent")}
      </a>

      {/* Below md the link list would push the page off screen: a select. */}
      <label className="mb-4 block md:hidden">
        <span className="mb-1 block text-xs text-muted-foreground">{t("layout.settings.sectionLabel")}</span>
        <select
          className="h-11 w-full rounded-md border border-input bg-background px-3 text-sm"
          value={current?.to ?? ""}
          onChange={(e) => navigate(e.target.value)}
        >
          {groups.map(({ group, links }) => (
            <optgroup key={group} label={t(group)}>
              {links.map((s) => (
                <option key={s.to} value={s.to}>
                  {t(s.labelKey)}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
      </label>

      <div className="grid grid-cols-1 gap-6 md:grid-cols-[11rem_minmax(0,1fr)]">
        <nav className="hidden md:block space-y-4">
          {groups.map(({ group, links }) => (
            <div key={group} className="space-y-0.5">
              <div className="px-2 pb-1 text-xs text-muted-foreground">{t(group)}</div>
              {links.map((s) => (
                <NavLink
                  key={s.to}
                  to={s.to}
                  className={({ isActive }) =>
                    cn(
                      "flex min-h-8 items-center gap-2.5 rounded-md px-2 text-sm transition-colors",
                      isActive
                        ? "bg-accent text-accent-foreground"
                        : "text-muted-foreground hover:bg-accent/50 hover:text-foreground",
                    )
                  }
                >
                  <s.icon className="h-4 w-4 shrink-0" aria-hidden />
                  <span className="min-w-0 break-words py-1 leading-tight">{t(s.labelKey)}</span>
                </NavLink>
              ))}
            </div>
          ))}
        </nav>

        <main id="settings-content" tabIndex={-1} className="min-w-0 space-y-4 focus:outline-none">
          <header className="flex min-h-9 items-center gap-1.5">
            <h1 className="text-xl font-semibold tracking-tight">{title}</h1>
            {current ? <HelpTip label={t("common.about", { topic: title })}>{t(current.helpKey)}</HelpTip> : null}
          </header>
          <Suspense fallback={<RouteFallback />}>
            <Outlet />
          </Suspense>
        </main>
      </div>
    </div>
  );
}
