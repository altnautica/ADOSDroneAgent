import {
  BatteryMedium,
  Wrench,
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
  ShieldAlert,
  Signal,
  UserCog,
  Wifi,
  type LucideIcon,
  Activity,
  Aperture,
} from "lucide-react";
import { Suspense } from "react";
import type { ParseKeys } from "i18next";
import { useTranslation } from "react-i18next";
import { NavLink, Outlet, useLocation, useNavigate } from "react-router-dom";

import type { AllowedProfile } from "@/components/profile-gate";
import { RouteFallback } from "@/components/route-fallback";
import { useNodeProfile } from "@/hooks/use-node-profile";
import { useNodeHostKind } from "@/hooks/use-node-host-kind";
import type { HostKind } from "@/lib/node-identity";
import { useStatus } from "@/hooks/use-status";
import type { Profile } from "@ados/web-shared/api/types.ts";
import { cn } from "@/lib/utils";

// The settings nav is grouped into two tiers: a small uppercase group header
// over its section links. The nav grew past a dozen entries once the curated
// on-box config pages landed, so a flat list stopped being scannable. The
// group set + order mirrors the GCS node-settings sidebar so the on-box
// dashboard and the GCS reach the same pages under the same headers.
type SettingsGroup =
  | "Identity"
  | "Link & network"
  | "Video & vision"
  | "Remote access"
  | "System & safety";

const GROUP_ORDER: readonly SettingsGroup[] = [
  "Identity",
  "Link & network",
  "Video & vision",
  "Remote access",
  "System & safety",
];

const GROUP_LABEL_KEYS: Record<SettingsGroup, ParseKeys> = {
  "Identity": "layout.settings.groupIdentity",
  "Link & network": "layout.settings.groupLink",
  "Video & vision": "layout.settings.groupVideo",
  "Remote access": "layout.settings.groupRemote",
  "System & safety": "layout.settings.groupSystem",
};

interface SectionLink {
  to: string;
  labelKey: ParseKeys;
  icon: LucideIcon;
  blurbKey: ParseKeys;
  group: SettingsGroup;
  /** Profiles this page applies to. Absent = every profile. Mirrors the GCS
   * node-settings gates and the route's own ProfileGate so the nav never
   * offers a page whose writes are inert on this profile. During the
   * pre-detect ("auto"/"unknown") phase every page stays visible. */
  allow?: AllowedProfile[];
  /** Host kinds this page applies to. Absent = every kind. A page that
   * configures something only an appliance runs (the access point, the HDMI
   * kiosk) is restricted to `appliance`: a personal computer has none of it.
   * Mirrors the route table's `hosts`, so the nav never offers a page whose
   * writes are inert on this machine. */
  hosts?: HostKind[];
}

/** Whether a section shows on `profile` / `host`, matching the ProfileGate
 * convention: ungated pages always show; during pre-detect every page shows;
 * otherwise the concrete profile (and host kind) must be in the allow list. */
function sectionVisible(
  allow: AllowedProfile[] | undefined,
  profile: Profile,
  hosts: HostKind[] | undefined,
  host: HostKind,
): boolean {
  if (profile === "auto" || profile === "unknown") return true;
  if (allow && !allow.includes(profile as AllowedProfile)) return false;
  if (hosts && host !== "unknown" && !hosts.includes(host)) return false;
  return true;
}

const SECTIONS: SectionLink[] = [
  // IDENTITY
  {
    to: "/settings/profile",
    labelKey: "nav.profile",
    icon: UserCog,
    blurbKey: "layout.settings.profileBlurb",
    group: "Identity",
  },
  // LINK & NETWORK
  {
    to: "/settings/network",
    labelKey: "nav.network",
    icon: Wifi,
    blurbKey: "layout.settings.networkBlurb",
    group: "Link & network",
    // Uplinks, failover and the access point belong to the uplink router, which
    // a personal computer does not run: its Wi-Fi and routes are its owner's.
    hosts: ["appliance"],
  },
  {
    to: "/settings/cellular",
    labelKey: "nav.cellular",
    icon: Signal,
    blurbKey: "layout.settings.cellularBlurb",
    group: "Link & network",
  },
  {
    to: "/settings/mac-pin",
    labelKey: "nav.macPin",
    icon: Fingerprint,
    blurbKey: "layout.settings.macPinBlurb",
    group: "Link & network",
  },
  {
    to: "/settings/discovery",
    labelKey: "nav.discovery",
    icon: Radar,
    blurbKey: "layout.settings.discoveryBlurb",
    group: "Link & network",
  },
  {
    to: "/settings/mavlink",
    labelKey: "nav.mavlink",
    icon: Route,
    blurbKey: "layout.settings.mavlinkBlurb",
    group: "Link & network",
    // MAVLink routing is the FC-connected surface (drone, or a visor's sensor
    // hub); a ground station has no MAVLink router to configure.
    allow: ["drone", "visor"],
  },
  // VIDEO & VISION
  {
    to: "/settings/vision",
    labelKey: "nav.vision",
    icon: Eye,
    blurbKey: "layout.settings.visionBlurb",
    group: "Video & vision",
    // The on-board vision engine runs on a camera node; a ground station has none.
    allow: ["drone", "visor"],
  },
  {
    to: "/settings/camera",
    labelKey: "nav.camera",
    icon: Monitor,
    blurbKey: "layout.settings.cameraBlurb",
    group: "Video & vision",
    // Only a camera node (drone or visor) owns an encode pipeline.
    allow: ["drone", "visor"],
  },
  {
    to: "/settings/capture",
    labelKey: "nav.capture",
    icon: Aperture,
    blurbKey: "layout.settings.captureBlurb",
    group: "Video & vision",
    // Capture sessions run on a visor.
    allow: ["visor"],
  },
  {
    to: "/settings/sensors",
    labelKey: "nav.sensors",
    icon: Activity,
    blurbKey: "layout.settings.sensorsBlurb",
    group: "Video & vision",
    allow: ["drone", "visor"],
  },
  {
    to: "/settings/swarm",
    labelKey: "nav.swarm",
    icon: Boxes,
    blurbKey: "layout.settings.swarmBlurb",
    group: "Video & vision",
    // Swarm coordination is a drone-fleet surface.
    allow: ["drone"],
  },
  // REMOTE ACCESS
  {
    to: "/settings/remote-access",
    labelKey: "nav.remoteAccess",
    icon: Network,
    blurbKey: "layout.settings.remoteAccessBlurb",
    group: "Remote access",
  },
  // SYSTEM & SAFETY
  {
    to: "/settings/region",
    labelKey: "nav.region",
    icon: Globe,
    blurbKey: "layout.settings.regionBlurb",
    group: "System & safety",
    // The operating region governs the RF radio; only the radio profiles have
    // a regulatory domain to set.
    allow: ["drone", "ground_station"],
  },
  {
    to: "/settings/aircraft-setup",
    labelKey: "nav.aircraftSetup",
    icon: Wrench,
    blurbKey: "layout.settings.aircraftSetupBlurb",
    group: "System & safety",
    // The setup wizard drives the flight controller attached to this drone.
    allow: ["drone"],
  },
  {
    to: "/settings/battery",
    labelKey: "nav.battery",
    icon: BatteryMedium,
    blurbKey: "layout.settings.batteryBlurb",
    group: "System & safety",
    // Battery telemetry comes from the flight controller or sensor hub.
    allow: ["drone", "visor"],
  },
  {
    to: "/settings/self-heal",
    labelKey: "nav.selfHeal",
    icon: HeartPulse,
    blurbKey: "layout.settings.selfHealBlurb",
    group: "System & safety",
  },
  {
    to: "/settings/security",
    labelKey: "nav.security",
    icon: Lock,
    blurbKey: "layout.settings.securityBlurb",
    group: "System & safety",
  },
  {
    to: "/settings/display",
    labelKey: "nav.display",
    icon: Monitor,
    blurbKey: "layout.settings.displayBlurb",
    group: "System & safety",
    allow: ["ground_station"],
    // The local renderer and the HDMI kiosk are the box's console; a personal
    // computer keeps its own.
    hosts: ["appliance"],
  },
  {
    to: "/settings/advanced",
    labelKey: "nav.advanced",
    icon: Cpu,
    blurbKey: "layout.settings.advancedBlurb",
    group: "System & safety",
  },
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
  const groups = GROUP_ORDER.map((group) => ({
    group,
    links: SECTIONS.filter(
      (s) => s.group === group && sectionVisible(s.allow, profile, s.hosts, host),
    ),
  })).filter((g) => g.links.length > 0);
  const current = SECTIONS.find((s) => pathname === s.to || pathname.startsWith(`${s.to}/`))?.to ?? "";

  return (
    <div className="container mx-auto px-4 py-6 max-w-5xl">
      <a
        href="#settings-content"
        className="sr-only focus:not-sr-only focus:absolute focus:z-50 focus:rounded-md focus:bg-background focus:px-3 focus:py-2 focus:ring-1 focus:ring-ring"
      >
        {t("layout.settings.skipToContent")}
      </a>
      <header className="mb-6 flex items-start gap-3">
        <ShieldAlert className="h-6 w-6 text-warn mt-0.5 shrink-0" />
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">{t("layout.settings.title")}</h1>
          <p className="text-sm text-muted-foreground mt-1">
            {t("layout.settings.intro")}
          </p>
        </div>
      </header>

      {/* Below md the 17-link nav would push the page off screen: a select. */}
      <label className="mb-4 block md:hidden">
        <span className="mb-1 block text-xs text-muted-foreground">{t("layout.settings.sectionLabel")}</span>
        <select
          className="h-11 w-full rounded-md border border-input bg-background px-3 text-sm"
          value={current}
          onChange={(e) => navigate(e.target.value)}
        >
          {groups.map(({ group, links }) => (
            <optgroup key={group} label={t(GROUP_LABEL_KEYS[group])}>
              {links.map((s) => (
                <option key={s.to} value={s.to}>
                  {t(s.labelKey)}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
      </label>

      <div className="grid grid-cols-1 md:grid-cols-[220px_1fr] gap-6">
        <nav className="hidden md:block space-y-4">
          {groups.map(({ group, links }) => {
            return (
              <div key={group} className="space-y-1">
                <div className="px-3 text-[10px] font-medium uppercase tracking-wider text-muted-foreground">
                  {t(GROUP_LABEL_KEYS[group])}
                </div>
                {links.map((s) => {
                  const Icon = s.icon;
                  return (
                    <NavLink
                      key={s.to}
                      to={s.to}
                      className={({ isActive }) =>
                        cn(
                          "flex items-start gap-3 rounded-md px-3 py-2 text-sm transition-colors",
                          isActive
                            ? "bg-accent text-accent-foreground"
                            : "text-muted-foreground hover:bg-accent/50 hover:text-foreground",
                        )
                      }
                    >
                      <Icon className="h-4 w-4 mt-0.5 shrink-0" />
                      <div className="flex-1 min-w-0">
                        <div className="font-medium">{t(s.labelKey)}</div>
                        <div className="text-[11px] text-muted-foreground/80 mt-0.5">
                          {t(s.blurbKey)}
                        </div>
                      </div>
                    </NavLink>
                  );
                })}
              </div>
            );
          })}
        </nav>

        <main id="settings-content" tabIndex={-1} className="min-w-0 focus:outline-none">
          <Suspense fallback={<RouteFallback />}>
            <Outlet />
          </Suspense>
        </main>
      </div>
    </div>
  );
}
